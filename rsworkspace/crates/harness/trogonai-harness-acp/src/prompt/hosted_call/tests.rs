use std::num::{NonZeroU32, NonZeroU64};
use std::task::Context;
use std::time::{Duration, SystemTime};

use futures_executor::block_on;
use futures_util::task::noop_waker;
use serde_json::json;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{ModelId, StepId, ToolCallId, ToolName, ToolStatus};

use super::*;
use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::FrameSink;

fn hosted(history: Vec<Message>) -> (HostedCall, Collected) {
    let frames = Collected::default();
    let mut server = server_state_writing(frames.clone());
    server.active_session = Some(active_session());
    let handles = server.prompt_handles().expect("active session");
    let hook = HostedCall::new(&handles, history, Arc::default(), Arc::default());
    (hook, frames)
}

fn index(step: u64, call: u64) -> ModelCallIndex {
    ModelCallIndex {
        turn: NonZeroU64::MIN,
        step: StepId::new(step),
        call: NonZeroU64::new(call).expect("positive call number"),
        attempt: NonZeroU32::MIN,
    }
}

fn answer(
    hook: &HostedCall,
    frames: &Collected,
    call: ModelCallIndex,
    assembled: &[Message],
    response: Value,
) -> CallMessages {
    let mut pending = Box::pin(hook.before_call(call, assembled));
    assert!(
        pending
            .as_mut()
            .poll(&mut Context::from_waker(&noop_waker()))
            .is_pending()
    );
    let request: Value = serde_json::from_str(frames.frames().last().expect("request")).expect("JSON");
    assert_eq!(request["method"], "_libtrogonai/before_model_call");
    assert_eq!(
        request["params"],
        json!({
            "sessionId": hook.session_id.as_str(), "step": call.step.get(), "call": call.call.get()
        })
    );
    let id = request["id"].as_u64().expect("numeric request id");
    assert!(hook.outbound.deliver(id, Some(response), None));
    let result = block_on(pending);
    assert!(hook.outbound.pending_ids().is_empty());
    result
}

fn call(name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(format!("id-{name}")).expect("id"),
        ToolName::new(name).expect("name"),
        "{}".to_owned(),
    )
}

#[test]
fn hosted_corrections_follow_tool_results_and_survive_empty_polls_and_retries() {
    let history = vec![
        Message::user("status?"),
        Message::assistant(Some("waiting".to_owned()), vec![]),
    ];
    let (hook, frames) = hosted(history.clone());
    let mut live = vec![Message::system("system"), Message::user("send to Ali")];
    let mut expected = vec![live[0].clone()];
    expected.extend(history);
    expected.extend([live[1].clone(), Message::user("send to Mary")]);
    assert_eq!(
        answer(&hook, &frames, index(1, 1), &live, json!({"messages":["send to Mary"]})),
        CallMessages::Replace(expected.clone())
    );
    let send = call("send");
    let result = Message::tool_result(send.id.clone(), send.name.clone(), "new message", ToolStatus::Denied);
    let step = [Message::assistant(None, vec![send]), result];
    live.extend_from_slice(&step);
    expected.extend(step);
    hook.corrections.lock().unwrap().push("cancel that".to_owned());
    expected.extend([Message::user("cancel that"), Message::user("draft only")]);
    assert_eq!(
        answer(&hook, &frames, index(2, 2), &live, json!({"messages":["draft only"]})),
        CallMessages::Replace(expected.clone())
    );
    assert!(hook.corrections.lock().unwrap().is_empty());
    for next in [index(2, 2), index(2, 3)] {
        assert_eq!(
            answer(&hook, &frames, next, &live, json!({"messages":[]})),
            CallMessages::Replace(expected.clone())
        );
    }
    let later = Message::assistant(Some("drafted".to_owned()), vec![]);
    live.push(later.clone());
    expected.push(later);
    assert_eq!(
        answer(&hook, &frames, index(3, 4), &live, json!({"messages":[]})),
        CallMessages::Replace(expected)
    );
}

#[test]
fn only_an_explicit_checkpoint_approval_allows_an_unchanged_request() {
    let (hook, frames) = hosted(vec![]);
    let live = [Message::user("question")];
    let call = index(1, 1);
    assert_eq!(
        answer(&hook, &frames, call, &live, json!({"messages":[]})),
        CallMessages::Keep
    );
    for malformed in [
        Value::Null,
        json!({}),
        json!([[]]),
        json!({"messages":false}),
        json!({"messages":["first",null]}),
        json!({"messages":[" "]}),
        json!({"messages":[],"abort":true}),
    ] {
        let (hook, frames) = hosted(vec![]);
        assert_eq!(answer(&hook, &frames, call, &live, malformed), CallMessages::Abort);
        assert!(!hook.cancelled.load(Ordering::SeqCst));
    }
}

#[test]
fn failed_cancelled_and_dropped_host_checks_release_their_outbound_slots() {
    let mut server = crate::fixture::server_state();
    server.active_session = Some(active_session());
    let handles = server.prompt_handles().expect("active session");
    let hook = HostedCall::new(&handles, vec![], Arc::default(), Arc::default());
    let live = [Message::user("question")];
    let mut previous = None;
    for mode in ["unknown method", "withdrawn checkpoint", "dropped", "late cancellation"] {
        let mut pending = Box::pin(hook.before_call(index(1, 1), &live));
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(&noop_waker()))
                .is_pending()
        );
        let id = hook.outbound.pending_ids()[0];
        if let Some(stale) = previous {
            assert!(!hook.outbound.deliver(stale, Some(json!({"messages":[]})), None));
        }
        previous = Some(id);
        match mode {
            "unknown method" => assert!(hook.outbound.deliver(id, None, Some(json!({"code":-32601})))),
            "withdrawn checkpoint" => hook.outbound.cancel_all(),
            "dropped" => {
                drop(pending);
                assert!(!hook.cancelled.load(Ordering::SeqCst));
                assert!(hook.outbound.pending_ids().is_empty());
                continue;
            }
            _ => {
                assert!(hook.outbound.deliver(id, Some(json!({"messages":[]})), None));
                server.handle_cancel();
            }
        }
        assert_eq!(block_on(pending), CallMessages::Abort);
        assert_eq!(
            hook.cancelled.load(Ordering::SeqCst),
            mode == "late cancellation",
            "{mode}"
        );
        assert!(hook.outbound.pending_ids().is_empty());
    }
    assert_eq!(block_on(hook.before_call(index(1, 1), &live)), CallMessages::Abort);
    assert!(hook.cancelled.load(Ordering::SeqCst));
    assert!(hook.outbound.pending_ids().is_empty());
}

#[test]
fn a_broken_host_connection_cannot_admit_a_model_call() {
    struct Disconnected;
    impl FrameSink for Disconnected {
        fn send(&mut self, _: &str) -> Result<(), String> {
            Err("closed".to_owned())
        }
    }
    let (mut hook, _) = hosted(vec![]);
    hook.writer = SharedWriter::new(Box::new(Disconnected));
    assert_eq!(block_on(hook.before_call(index(1, 1), &[])), CallMessages::Abort);
    assert!(!hook.cancelled.load(Ordering::SeqCst));
    assert!(hook.outbound.pending_ids().is_empty());
}

#[test]
fn a_full_table_blocks_the_call_without_disturbing_other_questions() {
    let (hook, frames) = hosted(vec![]);
    let ids: Vec<_> = (0..crate::outbound::MAX_PENDING_OUTBOUND)
        .map(|_| hook.outbound.begin_permission_request().expect("a free slot"))
        .collect();
    assert_eq!(block_on(hook.before_call(index(1, 1), &[])), CallMessages::Abort);
    assert!(!hook.cancelled.load(Ordering::SeqCst));
    assert_eq!(hook.outbound.pending_ids(), ids);
    assert!(frames.frames().is_empty());
}

#[test]
fn the_host_gate_sees_each_settled_batch_in_order_including_an_empty_batch() {
    let (hook, _) = hosted(vec![]);
    for calls in [vec![call("reply"), call("start"), call("read")], vec![]] {
        let reply = ProviderCompletion {
            tool_calls: calls,
            ..ProviderCompletion::default()
        };
        let report = ModelCallReport {
            call: index(1, 1),
            model: &ModelId::new("model").expect("model"),
            usage: reply.usage,
            started_at: SystemTime::UNIX_EPOCH,
            elapsed: Duration::ZERO,
            replaced: false,
            sent: &[],
            reply: &reply,
        };
        assert_eq!(block_on(hook.after_call(&report)), None);
        assert_eq!(*hook.batch.lock().unwrap(), reply.tool_calls);
    }
}
