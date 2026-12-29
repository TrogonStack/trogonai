use std::num::NonZeroU64;
use std::task::Context;

use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use serde_json::{Value, json};
use trogonai_harness_contracts::HostToolReplayPolicy;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::{ToolCall, TurnId};

use super::*;
use crate::fixture::{Collected, active_session, server_state_writing};
use crate::hosted::HostedTurn;
use crate::hosted::tool_state::ToolState;
use crate::wire::{SessionMethods, parse_initialize_request};

struct Callbacks {
    handles: PromptHandles<OfflineTransport>,
    hosted: Arc<HostedTurn>,
    frames: Collected,
}

type Pending<'a> = LocalBoxFuture<'a, ToolOutcome>;

fn answer(call: Pending<'_>) -> ToolOutcome {
    call.now_or_never().expect("the callback must have finished")
}

impl Callbacks {
    fn new() -> Self {
        let frames = Collected::default();
        let mut server = server_state_writing(frames.clone());
        server.active_session = Some(active_session());
        let params = json!({
            "protocolVersion":1, "clientCapabilities":{"_meta":{"libtrogonai":{
                "instructions":"Answer", "hosted":{"version":1,"maxSteps":2,"reconcileTools":true},
                "tools":[
                    {"name":"lookup","description":"Lookup","inputSchema":{"type":"object"},
                     "executionPolicy":{"effect":"read_only","replay":"never","concurrency":{"boundedRead":2}}},
                    {"name":"send","description":"Send","inputSchema":{"type":"object"},"exclusive":true}
                ]
            }}}
        });
        let init = parse_initialize_request(Some(&params), true, SessionMethods::NONE).expect("initialize");
        let (hosted, _, _) = HostedTurn::parse(&init, Some(&params), Default::default()).expect("hosted turn");
        let hosted = Arc::new(hosted);
        let calls: Vec<_> = [("first", "lookup"), ("second", "lookup"), ("only", "send")]
            .into_iter()
            .map(|(id, name)| ToolCall::local(ToolCallId::from_static(id), ToolName::from_static(name), "{}".into()))
            .collect();
        hosted
            .tool_state
            .as_ref()
            .expect("ledger")
            .begin_batch(&calls, &hosted.exclusive_tools);
        *hosted.batch.lock().expect("batch") = calls;
        server.connection.borrow_mut().host_tools_manifest = init.host_tools_manifest;
        server.connection.borrow_mut().hosted = Some(hosted.clone());
        let handles = server.prompt_handles().expect("handles");
        Self {
            handles,
            hosted,
            frames,
        }
    }

    fn state(&self) -> &ToolState {
        self.hosted.tool_state.as_deref().expect("ledger")
    }

    fn request(&self, index: usize, approved: bool) -> Pending<'_> {
        let call = self.hosted.batch.lock().expect("batch")[index].clone();
        if approved {
            self.hosted
                .approvals
                .lock()
                .expect("approvals")
                .insert(call.id.clone(), call.clone());
        }
        let invocation = HostToolInvocation {
            session_id: self.handles.session.session_id.clone(),
            turn_id: TurnId::new(1),
            call_id: call.id,
            name: call.name,
            arguments_json: call.arguments_json,
            workspace_ids: Vec::new(),
            input_bytes: NonZeroU64::new(2).expect("input"),
            max_result_bytes: NonZeroU64::new(4096).expect("limit"),
            deadline: None,
            cancel: self.handles.session.cancel_token.clone(),
            replay_policy: HostToolReplayPolicy::Never,
            approved_read: None,
            home: None,
            read_judge: None,
        };
        Box::pin(call_host_tool(&self.handles, invocation))
    }

    fn wait_for(&self, call: &mut Pending<'_>, method: &str) -> u64 {
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(call.as_mut().poll(&mut context).is_pending());
        let frame: Value = serde_json::from_str(self.frames.frames().last().expect("request")).expect("JSON");
        assert_eq!(frame["method"], method);
        frame["id"].as_u64().expect("id")
    }

    fn start(&self, index: usize) -> (Pending<'_>, u64) {
        let mut call = self.request(index, true);
        let checkpoint = self.wait_for(&mut call, "_libtrogonai/before_tool_call");
        assert!(
            self.handles
                .outbound
                .deliver(checkpoint, Some(json!({"messages":[]})), None)
        );
        let id = self.wait_for(&mut call, crate::wire::TOOL_CALL_METHOD);
        (call, id)
    }

    fn unknown(&self) -> Value {
        let data = self.state().error().expect("error").data.expect("data").to_value();
        assert_eq!(data["code"], "TOOL_OUTCOME_UNKNOWN");
        assert_eq!(data["toolBatches"], self.state().batches());
        data
    }
}

#[test]
fn hosted_policy_reaches_both_registries_without_waiving_permission_or_changing_generic_acp() {
    let callbacks = Callbacks::new();
    let mut server = server_state_writing(Collected::default());
    server.connection = callbacks.handles.connection.clone();
    for hosted in [true, false] {
        if !hosted {
            server.connection.borrow_mut().hosted = None;
        }
        let live = ActiveToolSet::for_turn(&callbacks.handles, None).expect("live registry");
        let replay = crate::tool_call_presentation::active_tool_registry(&server, &server.cfg);
        for registry in [&live.registry, &replay] {
            let tool = registry.get(&ToolName::from_static("lookup")).expect("lookup");
            assert_eq!(tool.runs_in_parallel(), hosted);
            assert_eq!(tool.parallel_capacity().get(), if hosted { 2 } else { 1 });
            assert!(tool.requires_approval());
        }
    }
}

#[test]
fn approved_reads_overlap_and_settle_in_reverse_order_without_reusing_permission() {
    let callbacks = Callbacks::new();
    assert!(answer(callbacks.request(0, false)).is_error);
    assert!(answer(callbacks.request(2, true)).is_error);
    assert!(callbacks.frames.frames().is_empty());
    let (first, left) = callbacks.start(0);
    let (second, right) = callbacks.start(1);
    assert_eq!(callbacks.handles.outbound.pending_ids(), [left, right]);
    assert!(callbacks.handles.outbound.deliver(
        right,
        Some(json!({"toolCallId":"second","content":"failed","isError":true})),
        None
    ));
    assert!(answer(second).is_error);
    assert!(
        callbacks
            .handles
            .outbound
            .deliver(left, Some(json!({"toolCallId":"first","content":"ok"})), None)
    );
    assert_eq!(answer(first).content, "ok");
    assert!(answer(callbacks.request(0, false)).is_error);
    assert!(callbacks.state().error().is_none());
    assert_eq!(
        callbacks.state().batches(),
        json!([[
            {"toolCallId":"first","name":"lookup","outcome":"succeeded"},
            {"toolCallId":"second","name":"lookup","outcome":"failed"},
            {"toolCallId":"only","name":"send","outcome":"skipped_exclusive"}
        ]])
    );
}

#[test]
fn a_correction_supersedes_only_undispatched_reads() {
    let callbacks = Callbacks::new();
    let (first, left) = callbacks.start(0);
    let mut second = callbacks.request(1, true);
    let checkpoint = callbacks.wait_for(&mut second, "_libtrogonai/before_tool_call");
    assert!(
        callbacks
            .handles
            .outbound
            .deliver(checkpoint, Some(json!({"messages":["stop"]})), None)
    );
    assert!(answer(second).is_error);
    assert_eq!(callbacks.handles.outbound.pending_ids(), [left]);
    assert!(
        callbacks
            .handles
            .outbound
            .deliver(left, Some(json!({"toolCallId":"first","content":"ok"})), None)
    );
    assert!(!answer(first).is_error);
    assert_eq!(callbacks.state().batches()[0][1]["outcome"], "superseded");
    assert_eq!(*callbacks.hosted.corrections.lock().expect("corrections"), ["stop"]);
}

#[test]
fn cancellation_or_lost_responses_leave_every_affected_id_unknown() {
    for failure in ["cancel", "missing", "mismatch", "drop"] {
        let callbacks = Callbacks::new();
        let (first, left) = callbacks.start(0);
        let (second, right) = callbacks.start(1);
        let outbound = &callbacks.handles.outbound;
        if failure == "drop" {
            drop(first);
            drop(second);
        } else {
            match failure {
                "cancel" => callbacks.handles.session.cancel_token.cancel(),
                "missing" => assert!(outbound.deliver(right, None, None)),
                _ => assert!(outbound.deliver(right, Some(json!({"toolCallId":"first","content":"wrong"})), None)),
            }
            assert!(answer(second).is_error);
            assert!(answer(first).is_error);
        }
        assert!(outbound.pending_ids().is_empty());
        assert!(!outbound.deliver(left, Some(json!({"toolCallId":"first","content":"late"})), None));
        let data = callbacks.unknown();
        assert_eq!(data["toolCallId"], "first");
        assert_eq!(data["toolBatches"][0][0]["outcome"], "unknown");
        assert_eq!(data["toolBatches"][0][1]["outcome"], "unknown");
        assert_eq!(data["toolBatches"][0][2]["outcome"], "skipped_exclusive");
    }
}

#[test]
fn a_terminal_result_cannot_hide_an_unanswered_sibling() {
    let callbacks = Callbacks::new();
    let (first, _) = callbacks.start(0);
    let (second, right) = callbacks.start(1);
    assert!(callbacks.handles.outbound.deliver(
        right,
        Some(json!({"toolCallId":"second","content":"done","terminal":true})),
        None
    ));
    assert!(!answer(second).is_error);
    assert!(callbacks.hosted.completed.load(Ordering::SeqCst));
    assert!(answer(first).is_error);
    let data = callbacks.unknown();
    assert_eq!(data["toolBatches"][0][0]["outcome"], "unknown");
    assert_eq!(data["toolBatches"][0][1]["outcome"], "terminal");
}

#[test]
fn cancellation_at_a_checkpoint_never_creates_a_dispatch_receipt() {
    let callbacks = Callbacks::new();
    let (first, _) = callbacks.start(0);
    let mut second = callbacks.request(1, true);
    callbacks.wait_for(&mut second, "_libtrogonai/before_tool_call");
    callbacks.handles.session.cancel_token.cancel();
    assert!(answer(second).is_error);
    assert!(answer(first).is_error);
    assert!(callbacks.handles.outbound.pending_ids().is_empty());
    let data = callbacks.unknown();
    assert_eq!(data["toolBatches"][0][0]["outcome"], "unknown");
    assert_eq!(data["toolBatches"][0][1]["outcome"], "not_dispatched");
}
