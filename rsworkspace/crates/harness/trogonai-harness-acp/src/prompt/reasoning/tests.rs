use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::ModeId;

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::RequestId;
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt_seam::PromptRequest;

fn turn() -> (Collected, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&request()));
    (sink, context)
}

fn request() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

#[test]
fn a_reasoning_delta_reaches_the_client_as_a_thought_chunk() {
    let (sink, context) = turn();

    context.push_reasoning_delta("considering");

    let frames = sink.frames();
    assert_eq!(1, frames.len());
    let sent: serde_json::Value = serde_json::from_str(&frames[0]).expect("a frame is one json object");
    assert_eq!("agent_thought_chunk", sent["params"]["update"]["sessionUpdate"]);
    assert_eq!("considering", sent["params"]["update"]["content"]["text"]);
}

#[test]
fn one_run_of_reasoning_is_one_thought_and_text_between_runs_starts_another() {
    let context = crate::fixture::turn_with_distinct_ids(&request());

    let first = context.thought_message_id();
    let same = context.thought_message_id();
    let answer = context.assistant_message_id();
    let second = context.thought_message_id();

    assert_eq!(first, same);
    assert_ne!(first, second);
    assert_ne!(answer, first);
    assert_ne!(answer, second);
}

#[test]
fn a_thought_does_not_split_the_answer_around_it() {
    let context = crate::fixture::turn_with_distinct_ids(&request());

    let before = context.assistant_message_id();
    let _thought = context.thought_message_id();
    let after = context.assistant_message_id();

    assert_eq!(before, after);
}
#[test]
fn a_source_reasoning_observation_reaches_the_acp_client() {
    let (sink, context) = turn();
    futures_executor::block_on(trogonai_harness_agent::runtime_deps::TextEmitter::observe(
        &context,
        trogonai_harness_output::session_event::SessionEvent::ReasoningChunk {
            text: "considering from the shared driver".into(),
        },
    ));
    let frames = sink.frames();
    assert_eq!(frames.len(), 1);
    let frame: serde_json::Value = serde_json::from_str(&frames[0]).unwrap();
    assert_eq!(frame["params"]["update"]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(
        frame["params"]["update"]["content"]["text"],
        "considering from the shared driver"
    );
}
