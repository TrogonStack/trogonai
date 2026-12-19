use std::cell::RefCell;
use std::rc::Rc;

use futures_executor::block_on;
use trogonai_harness_agent::runtime_deps::{ReportedUsage, UsageTally};
use trogonai_harness_contracts::permission::PermissionMode;

use super::*;
use crate::wire::ProtocolVersion;
use trogonai_harness_output::session_event::SessionEvent;

#[test]
fn reported_reasoning_usage_accumulates_without_inventing_missing_counts() {
    let mut reasoning = None;
    accumulate_usage(&mut reasoning, Some(2), true);
    accumulate_usage(&mut reasoning, Some(3), false);
    assert_eq!(reasoning, Some(5));

    let mut unknown = Some(2);
    accumulate_usage(&mut unknown, None, false);
    accumulate_usage(&mut unknown, Some(3), false);
    assert_eq!(unknown, None);
}

type TestTurn = SharedTurn<trogonai_harness_host::memory::OfflineTransport>;

/// A turn that streams through [`SharedTurn`], as a real one does, on a
/// connection that settled on `version`, with every generated id distinct.
fn streaming_turn(version: ProtocolVersion) -> (crate::fixture::Collected, TestTurn) {
    let sink = crate::fixture::Collected::default();
    let request = PromptRequest {
        input: Default::default(),
        id: None,
        params: None,
        mode: trogonai_harness_types::ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    };
    let context = crate::fixture::turn_writing_with_distinct_ids(sink.clone(), &request);
    context.handles().connection.borrow_mut().protocol_version = version;
    (sink, SharedTurn::new(Rc::new(RefCell::new(context))))
}

fn say(turn: &TestTurn, text: &str) {
    block_on(TextEmitter::push_text(
        turn,
        TextEmission::AssistantSource(text.to_owned()),
    ));
}

fn think(turn: &TestTurn, text: &str) {
    block_on(TextEmitter::observe(
        turn,
        trogonai_harness_output::session_event::SessionEvent::ReasoningChunk { text: text.to_owned() },
    ));
}

fn call_tool(turn: &TestTurn, id: &str) {
    let call = trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new(id).expect("valid call id"),
        trogonai_harness_types::ToolName::new("read_file").expect("valid tool name"),
        "{}".to_owned(),
    );
    turn.shared()
        .borrow_mut()
        .send_tool_call_pending(&call)
        .expect("the call is announced");
}

/// The `messageId` of every chunk of `kind` the client was sent, in order.
fn chunk_ids(sink: &crate::fixture::Collected, kind: &str) -> Vec<String> {
    sink.frames()
        .iter()
        .map(|frame| serde_json::from_str::<serde_json::Value>(frame).expect("a json frame"))
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == kind)
        .map(|frame| {
            frame["params"]["update"]["messageId"]
                .as_str()
                .expect("every chunk names its message")
                .to_owned()
        })
        .collect()
}

/// Which message each chunk joined, numbered in the order the messages began.
fn messages(ids: &[String]) -> Vec<usize> {
    let mut seen: Vec<&String> = Vec::new();
    ids.iter()
        .map(|id| {
            seen.iter().position(|known| *known == id).unwrap_or_else(|| {
                seen.push(id);
                seen.len() - 1
            })
        })
        .collect()
}

const VERSIONS: [ProtocolVersion; 2] = [ProtocolVersion::V1, ProtocolVersion::V2];

#[test]
fn every_chunk_of_one_streamed_answer_shares_one_message_id() {
    for version in VERSIONS {
        let (sink, turn) = streaming_turn(version);

        for chunk in ["The", " answer", " is", " forty", "-two."] {
            say(&turn, chunk);
        }

        let answer = chunk_ids(&sink, "agent_message_chunk");
        assert_eq!(messages(&answer), [0, 0, 0, 0, 0], "{version:?}");
    }
}

#[test]
fn a_tool_call_between_two_answers_starts_a_new_message() {
    for version in VERSIONS {
        let (sink, turn) = streaming_turn(version);

        say(&turn, "Let me");
        say(&turn, " look.");
        call_tool(&turn, "call-1");
        say(&turn, "Found");
        say(&turn, " it.");

        let answer = chunk_ids(&sink, "agent_message_chunk");
        assert_eq!(messages(&answer), [0, 0, 1, 1], "{version:?}");
    }
}

#[test]
fn thought_chunks_share_one_id_per_thought_block() {
    for version in VERSIONS {
        let (sink, turn) = streaming_turn(version);

        think(&turn, "The user");
        think(&turn, " wants a file.");
        say(&turn, "Reading");
        say(&turn, " it.");
        think(&turn, "Then");
        think(&turn, " summarize.");
        call_tool(&turn, "call-1");
        think(&turn, "Done");
        think(&turn, " reading.");

        let thoughts = chunk_ids(&sink, "agent_thought_chunk");
        let answer = chunk_ids(&sink, "agent_message_chunk");
        assert_eq!(messages(&thoughts), [0, 0, 1, 1, 2, 2], "{version:?}");
        assert_eq!(messages(&answer), [0, 0], "{version:?}");
        assert!(!thoughts.contains(&answer[0]), "{version:?}");
    }
}

fn shared_turn() -> SharedTurn<trogonai_harness_host::memory::OfflineTransport> {
    let (registry, _) = crate::prompt::test_support::test_acp_context_registry();
    let context = crate::prompt::test_support::init_test_acp_state(registry, PermissionMode::Ask);
    SharedTurn::new(Rc::new(RefCell::new(context)))
}

#[test]
fn reply_callbacks_retain_cache_presence_and_count_a_reply_only_once() {
    let turn = shared_turn();
    let position = trogonai_harness_agent::runtime_deps::ReplyUsagePosition {
        turn: trogonai_harness_types::lifecycle_id::TurnId::new(11),
        step: trogonai_harness_types::lifecycle_id::StepId::new(2),
        reply: std::num::NonZeroU64::MIN,
    };
    let usage = ProviderUsage {
        input_tokens: Some(9),
        output_tokens: Some(0),
        cache_read_tokens: Some(0),
        cache_write_tokens: None,
        reasoning_tokens: Some(0),
        charged_micros: None,
    };
    block_on(turn.report_reply_usage(position, usage)).unwrap();
    block_on(turn.report_reply_usage(position, usage)).unwrap();
    assert_eq!(*turn.turn.borrow().handles().session.kernel_turn_usage.borrow(), usage);
    let changed = ProviderUsage {
        cache_write_tokens: Some(0),
        ..usage
    };
    assert!(matches!(
        block_on(turn.report_reply_usage(position, changed)),
        Err(trogonai_harness_agent::runtime_deps::UsagePersistenceError::Conflict)
    ));
    assert_eq!(*turn.turn.borrow().handles().session.kernel_turn_usage.borrow(), usage);
}

#[test]
fn prompt_usage_sums_generation_reports() {
    let turn = shared_turn();
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(10),
            output: Some(25),
        },
        Some(2),
    ));
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(12),
            output: Some(30),
        },
        Some(3),
    ));

    let usage = *turn.turn.borrow().handles().session.kernel_turn_usage.borrow();
    assert_eq!(usage.input_tokens, Some(22));
    assert_eq!(usage.output_tokens, Some(55));
    assert_eq!(usage.reasoning_tokens, Some(5));
}

#[test]
fn a_missing_generation_reasoning_breakdown_stays_unknown_in_prompt_usage() {
    let turn = shared_turn();
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(10),
            output: Some(25),
        },
        Some(2),
    ));
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(12),
            output: Some(30),
        },
        None,
    ));

    let usage = *turn.turn.borrow().handles().session.kernel_turn_usage.borrow();
    assert_eq!(usage.input_tokens, Some(22));
    assert_eq!(usage.output_tokens, Some(55));
    assert_eq!(usage.reasoning_tokens, None);
    let result = crate::wire::prompt_response(crate::wire::ProtocolVersion::V1, StopReason::EndTurn, Some(usage))
        .expect("version 1 answers a prompt when its turn ends");
    let usage = &result["_meta"]["trogonai"]["usage"];
    assert!(usage.get("reasoningTokens").is_none());
    assert_eq!(usage["outputTokens"], 55);
}
#[derive(Default)]
struct SourceEvents(RefCell<Vec<trogonai_harness_output::session_event::SessionEvent>>);

impl trogonai_harness_output::session_event::SessionObserver for SourceEvents {
    fn observe(
        &self,
        _session: &trogonai_harness_types::SessionId,
        _turn: TurnId,
        event: trogonai_harness_output::session_event::SessionEvent,
    ) {
        self.0.borrow_mut().push(event);
    }
}

fn observed_shared_turn() -> (
    SharedTurn<trogonai_harness_host::memory::OfflineTransport>,
    Rc<SourceEvents>,
) {
    let sink = crate::fixture::Collected::default();
    let mut state = crate::fixture::server_state_writing(sink);
    state.active_session = Some(crate::fixture::active_session());
    let events = Rc::new(SourceEvents::default());
    let mut handles = state.prompt_handles().unwrap();
    handles.observation = Some(events.clone());
    let request = PromptRequest {
        input: Default::default(),
        id: None,
        params: None,
        mode: trogonai_harness_types::ModeId::new("inspect").unwrap(),
        permission_mode: PermissionMode::Ask,
    };
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&request))
        .with_turn(trogonai_harness_types::SourcedTurn::process(TurnId::new(1)));
    (SharedTurn::new(Rc::new(RefCell::new(context))), events)
}

#[test]
fn a_failed_turn_without_a_diagnostic_publishes_a_nonsecret_error_before_its_terminal() {
    let (turn, events) = observed_shared_turn();
    block_on(turn.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Failed, None)).unwrap();
    let events = events.0.borrow();
    assert!(matches!(&events[0], SessionEvent::Error { message } if !message.is_empty()));
    assert!(matches!(
        events.last(),
        Some(SessionEvent::TurnFinished {
            outcome: TurnPresentationOutcome::Failed
        })
    ));
}

#[test]
fn a_failed_turn_does_not_duplicate_a_classified_http_diagnostic() {
    let (turn, events) = observed_shared_turn();
    block_on(turn.push_http_error(HttpStatus::new(400), "fixture refusal", None));
    block_on(turn.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Failed, None)).unwrap();
    assert_eq!(
        events
            .0
            .borrow()
            .iter()
            .filter(|event| matches!(event, SessionEvent::Error { .. }))
            .count(),
        1
    );
}

#[test]
fn a_tool_s_own_model_spend_counts_toward_the_turn_but_not_the_context_used() {
    let turn = shared_turn();
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(10),
            output: Some(25),
        },
        None,
    ));
    let context_used = turn.turn.borrow().handles().session.context_used.get();

    turn.record(
        &ToolName::new("web_search").expect("a tool name"),
        &ToolUsage {
            input_tokens: 40,
            output_tokens: 12,
            web_search_requests: 1,
        },
    );
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(12),
            output: Some(30),
        },
        None,
    ));

    let usage = *turn.turn.borrow().handles().session.kernel_turn_usage.borrow();
    assert_eq!(usage.input_tokens, Some(62));
    assert_eq!(usage.output_tokens, Some(67));
    let after = turn.turn.borrow().handles().session.context_used.get();
    assert_eq!(
        after,
        context_used.after(ProviderUsage {
            input_tokens: Some(12),
            output_tokens: Some(30),
            ..ProviderUsage::default()
        })
    );
}

#[test]
fn a_tool_s_spend_before_the_first_model_report_is_kept() {
    let turn = shared_turn();
    turn.record(
        &ToolName::new("describe_image").expect("a tool name"),
        &ToolUsage {
            input_tokens: 7,
            output_tokens: 3,
            web_search_requests: 0,
        },
    );
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(10),
            output: Some(25),
        },
        Some(9),
    ));
    block_on(turn.report_reasoning_usage(
        ReportedUsage {
            input: Some(2),
            output: Some(4),
        },
        Some(1),
    ));

    let usage = *turn.turn.borrow().handles().session.kernel_turn_usage.borrow();
    assert_eq!((usage.input_tokens, usage.output_tokens), (Some(19), Some(32)));
    assert_eq!(usage.reasoning_tokens, Some(10));
}
