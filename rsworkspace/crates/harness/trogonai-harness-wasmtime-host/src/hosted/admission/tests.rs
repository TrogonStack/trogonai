use serde_json::{Value, json};

use super::{Admission, Lines, Turn};
use crate::hosted::constants::{MAX_FRAME_BYTES, MAX_WAITING_PROMPTS, MODEL_CHECKPOINT};

const PROMPT: &str = "prompt-1";

fn running() -> Admission {
    let admission = Admission::default();
    prompt(&admission, PROMPT);
    admission
}

fn client(admission: &Admission, frame: &Value) {
    admission.client_sent(frame.to_string().as_bytes());
}

fn guest(admission: &Admission, frame: &Value) {
    admission.guest_sent(frame.to_string().as_bytes());
}

fn prompt(admission: &Admission, id: &str) {
    client(
        admission,
        &json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":"s","prompt":[]}}),
    );
}

fn asks(admission: &Admission, id: i64, method: &str) {
    guest(
        admission,
        &json!({"jsonrpc":"2.0","id":id,"method":method,"params":{"sessionId":"s","step":1}}),
    );
}

fn answers(admission: &Admission, id: i64, result: &Value) {
    client(admission, &json!({"jsonrpc":"2.0","id":id,"result":result}));
}

fn approves(admission: &Admission, id: i64) {
    answers(admission, id, &json!({"messages":[]}));
}

#[test]
fn one_answered_checkpoint_admits_one_request() {
    let admission = running();
    assert!(!admission.spend());
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    assert!(admission.spend());
    assert!(!admission.spend(), "an approval covers one request");
    approves(&admission, 1);
    assert!(!admission.spend(), "a repeated answer approves nothing");
}

#[test]
fn asking_is_not_approval_and_neither_is_answering_early() {
    let admission = running();
    approves(&admission, 1);
    asks(&admission, 1, MODEL_CHECKPOINT);
    assert!(!admission.spend());
}

#[test]
fn every_step_and_retry_of_a_turn_asks_again() {
    let admission = running();
    for id in [1, 4, 7] {
        asks(&admission, id, MODEL_CHECKPOINT);
        approves(&admission, id);
        assert!(admission.spend(), "{id}");
        asks(&admission, id + 1, "session/request_permission");
        answers(&admission, id + 1, &json!({"outcome":{"outcome":"cancelled"}}));
        assert!(!admission.spend());
        asks(&admission, id + 2, "_libtrogonai/tool_call");
    }
}

#[test]
fn corrections_and_storage_grants_are_approvals() {
    for result in [
        json!({"messages":["Stop."]}),
        json!({"messages":[{"id":"change-7","text":"Stop."}]}),
        json!({"messages":[],"responses":{"store":false}}),
    ] {
        let admission = running();
        asks(&admission, 1, MODEL_CHECKPOINT);
        answers(&admission, 1, &result);
        assert!(admission.spend(), "{result}");
    }
}

#[test]
fn the_first_matching_answer_retires_the_checkpoint() {
    for refused in [
        json!({"id":1,"error":{"code":-32601,"message":"no"}}),
        json!({"id":1,"error":{"code":1,"message":"no"},"result":{"messages":[]}}),
        json!({"id":1,"result":{}}),
        json!({"id":1,"result":null}),
        json!({"id":1}),
        json!({"id":1,"result":{"messages":"go"}}),
        json!({"id":1,"result":{"messages":[" "]}}),
        json!({"id":1,"result":{"messages":[7]}}),
        json!({"id":1,"result":{"messages":[],"extra":true}}),
    ] {
        let admission = running();
        asks(&admission, 1, MODEL_CHECKPOINT);
        client(&admission, &refused);
        assert!(!admission.spend(), "{refused}");
        approves(&admission, 1);
        assert!(!admission.spend(), "a second answer after {refused}");
        asks(&admission, 2, MODEL_CHECKPOINT);
        approves(&admission, 2);
        assert!(admission.spend(), "a new checkpoint after {refused}");
    }
}

#[test]
fn answers_to_something_else_leave_the_checkpoint_open() {
    let admission = running();
    asks(&admission, 1, MODEL_CHECKPOINT);
    for other in [
        json!({"id":2,"result":{"messages":[]}}),
        json!({"id":"1","result":{"messages":[]}}),
        json!({"id":1,"method":"session/status","params":{"sessionId":"s"}}),
        json!({"method":"session/cancel","params":{"sessionId":"another"}}),
    ] {
        client(&admission, &other);
    }
    admission.client_sent(br#"{"id":2,"id":1,"result":{"messages":[]}}"#);
    admission.client_sent(b"not json");
    approves(&admission, 1);
    assert!(admission.spend());
}

#[test]
fn a_newer_checkpoint_replaces_what_came_before() {
    let admission = running();
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    asks(&admission, 2, MODEL_CHECKPOINT);
    assert!(!admission.spend(), "the older approval is gone");
    asks(&admission, 3, MODEL_CHECKPOINT);
    asks(&admission, 4, MODEL_CHECKPOINT);
    approves(&admission, 3);
    assert!(!admission.spend(), "a stale answer approves nothing");
    approves(&admission, 4);
    assert!(admission.spend());
}

#[test]
fn an_approval_does_not_outlive_the_next_question() {
    let admission = running();
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    asks(&admission, 2, "_libtrogonai/before_tool_call");
    assert!(!admission.spend());
}

#[test]
fn an_answer_to_another_question_cannot_be_reused_for_a_model_call() {
    let admission = running();
    asks(&admission, 4, "_libtrogonai/before_tool_call");
    for id in [4, 3] {
        asks(&admission, id, MODEL_CHECKPOINT);
        approves(&admission, id);
        assert!(!admission.spend(), "{id}");
    }
    asks(&admission, 5, MODEL_CHECKPOINT);
    asks(&admission, 5, "_libtrogonai/before_tool_call");
    approves(&admission, 5);
    assert!(!admission.spend(), "the client saw two questions under one ID");
}

#[test]
fn cancellation_ends_the_turns_model_calls() {
    for cancel in [
        json!({"method":"session/cancel","params":{"sessionId":"s"}}),
        json!({"method":"$/cancel_request","params":{"requestId":PROMPT}}),
    ] {
        let approved = running();
        asks(&approved, 1, MODEL_CHECKPOINT);
        approves(&approved, 1);
        client(&approved, &cancel);
        assert!(!approved.spend(), "an unspent approval after {cancel}");

        let asked = running();
        asks(&asked, 1, MODEL_CHECKPOINT);
        client(&asked, &cancel);
        approves(&asked, 1);
        assert!(!asked.spend(), "a late answer after {cancel}");
        asks(&asked, 2, MODEL_CHECKPOINT);
        approves(&asked, 2);
        assert!(!asked.spend(), "a new checkpoint after {cancel}");
    }
}

#[test]
fn cancelling_another_session_or_request_changes_nothing() {
    let admission = running();
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    client(
        &admission,
        &json!({"method":"session/cancel","params":{"sessionId":"other"}}),
    );
    client(
        &admission,
        &json!({"method":"$/cancel_request","params":{"requestId":"other"}}),
    );
    assert!(admission.spend());
}

#[test]
fn only_a_running_prompt_can_ask() {
    let idle = Admission::default();
    asks(&idle, 1, MODEL_CHECKPOINT);
    approves(&idle, 1);
    assert!(!idle.spend(), "no prompt");

    let ended = running();
    asks(&ended, 1, MODEL_CHECKPOINT);
    approves(&ended, 1);
    guest(&ended, &json!({"id":PROMPT,"result":{"stopReason":"end_turn"}}));
    assert!(!ended.spend(), "the turn is over");

    let foreign = running();
    guest(
        &foreign,
        &json!({"id":1,"method":MODEL_CHECKPOINT,"params":{"sessionId":"other"}}),
    );
    approves(&foreign, 1);
    assert!(!foreign.spend(), "another session");
}

#[test]
fn a_refused_prompt_leaves_the_turn_available() {
    let admission = running();
    // Sent before the refusal arrived, as a pipelining client may.
    prompt(&admission, "prompt-2");
    guest(
        &admission,
        &json!({"id":PROMPT,"error":{"code":-32602,"message":"blank"}}),
    );
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    assert!(admission.spend());
}

#[test]
fn a_failed_turn_is_not_available_again() {
    let admission = running();
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    guest(
        &admission,
        &json!({"id":PROMPT,"error":{"code":-32000,"message":"provider"}}),
    );
    assert!(!admission.spend());
    refuses_another_prompt(&admission);
}

/// A version 2 connection whose prompt was accepted and has one approval.
fn version_two() -> Admission {
    let admission = Admission::default();
    guest(&admission, &json!({"id":"init","result":{"protocolVersion":2}}));
    prompt(&admission, PROMPT);
    accepts(&admission, PROMPT);
    reports(&admission, &json!({"sessionUpdate":"state_update","state":"running"}));
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    admission
}

fn accepts(admission: &Admission, id: &str) {
    guest(admission, &json!({"jsonrpc":"2.0","id":id,"result":{"messageId":"m"}}));
}

fn reports(admission: &Admission, update: &Value) {
    guest(
        admission,
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":update}}),
    );
}

fn refuses_another_prompt(admission: &Admission) {
    prompt(admission, "again");
    accepts(admission, "again");
    asks(admission, 90, MODEL_CHECKPOINT);
    approves(admission, 90);
    assert!(!admission.spend(), "a second turn");
}

#[test]
fn a_version_two_turn_ends_when_it_says_why_it_is_idle() {
    for ending in [
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"error","error":{"code":1}}),
    ] {
        let admission = version_two();
        reports(&admission, &ending);
        assert!(!admission.spend(), "an unspent approval after {ending}");
        refuses_another_prompt(&admission);

        let asked = version_two();
        assert!(asked.spend());
        asks(&asked, 2, MODEL_CHECKPOINT);
        reports(&asked, &ending);
        approves(&asked, 2);
        assert!(!asked.spend(), "a late answer after {ending}");
    }
}

#[test]
fn progress_and_replayed_updates_do_not_end_a_version_two_turn() {
    let admission = version_two();
    for update in [
        json!({"sessionUpdate":"state_update","state":"running"}),
        json!({"sessionUpdate":"state_update","state":"requires_action"}),
        json!({"sessionUpdate":"user_message_chunk","messageId":"m","content":{"type":"text","text":"idle"}}),
        json!({"sessionUpdate":"replay_complete"}),
        json!({"sessionUpdate":"state_update","state":"idle"}),
    ] {
        reports(&admission, &update);
    }
    guest(
        &admission,
        &json!({"method":"session/update","params":{"sessionId":"other",
            "update":{"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}}}),
    );
    assert!(admission.spend());
}

#[test]
fn closing_the_session_withdraws_its_approval() {
    let close = json!({"id":"close","method":"session/close","params":{"sessionId":"s"}});
    let approved = version_two();
    client(&approved, &close);
    assert!(!approved.spend());
    asks(&approved, 2, MODEL_CHECKPOINT);
    approves(&approved, 2);
    assert!(!approved.spend(), "a checkpoint after the close");
    refuses_another_prompt(&approved);

    let asked = version_two();
    assert!(asked.spend());
    asks(&asked, 2, MODEL_CHECKPOINT);
    client(&asked, &close);
    approves(&asked, 2);
    assert!(!asked.spend(), "a late answer after the close");
}

#[test]
fn a_close_the_guest_refuses_changes_nothing() {
    for close in [
        json!({"id":"close","method":"session/close","params":{"sessionId":"other"}}),
        json!({"id":"close","method":"session/close","params":{"sessionId":"s","extra":true}}),
        json!({"id":"close","method":"session/close"}),
    ] {
        let admission = version_two();
        client(&admission, &close);
        guest(
            &admission,
            &json!({"id":"close","error":{"code":-32602,"message":"invalid"}}),
        );
        assert!(admission.spend(), "{close}");
        asks(&admission, 2, MODEL_CHECKPOINT);
        approves(&admission, 2);
        assert!(admission.spend(), "a later step after {close}");
    }

    // ACP v1 has no close, so its guest refuses this one.
    let first_version = running();
    asks(&first_version, 1, MODEL_CHECKPOINT);
    approves(&first_version, 1);
    client(
        &first_version,
        &json!({"id":"close","method":"session/close","params":{"sessionId":"s"}}),
    );
    assert!(first_version.spend());
}

#[test]
fn a_session_closed_before_its_prompt_can_still_run_one() {
    let admission = Admission::default();
    guest(&admission, &json!({"id":"init","result":{"protocolVersion":2}}));
    client(
        &admission,
        &json!({"id":"close","method":"session/close","params":{"sessionId":"s"}}),
    );
    reports(&admission, &json!({"sessionUpdate":"state_update","state":"idle"}));
    prompt(&admission, PROMPT);
    accepts(&admission, PROMPT);
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    assert!(admission.spend());
}

#[test]
fn keyed_retries_neither_disturb_the_turn_nor_accumulate() {
    let admission = version_two();
    for retry in 0..1_000 {
        let id = format!("retry-{retry}");
        prompt(&admission, &id);
        accepts(&admission, &id);
        client(
            &admission,
            &json!({"method":"$/cancel_request","params":{"requestId":id}}),
        );
    }
    assert!(matches!(&admission.state().turn, Turn::Running(prompt) if prompt.id == PROMPT));
    assert!(admission.spend());
    asks(&admission, 2, MODEL_CHECKPOINT);
    approves(&admission, 2);
    assert!(admission.spend());
}

#[test]
fn unsettled_prompts_are_bounded() {
    let admission = Admission::default();
    for sent in 0..1_000 {
        prompt(&admission, &format!("prompt-{sent}"));
    }
    assert!(matches!(&admission.state().turn, Turn::Waiting(prompts) if prompts.len() == MAX_WAITING_PROMPTS));
    asks(&admission, 1, MODEL_CHECKPOINT);
    approves(&admission, 1);
    assert!(admission.spend(), "the first still runs");
}

#[test]
fn a_guest_line_the_host_cannot_read_ends_admission() {
    for line in [
        &br#"{"id":1,"id":9,"method":"_libtrogonai/before_tool_call"}"#[..],
        b"not json",
    ] {
        let admission = running();
        admission.guest_sent(line);
        asks(&admission, 10, MODEL_CHECKPOINT);
        approves(&admission, 10);
        assert!(!admission.spend(), "{}", String::from_utf8_lossy(line));
    }
    let overlong = running();
    overlong.guest_sent_unreadable();
    asks(&overlong, 1, MODEL_CHECKPOINT);
    approves(&overlong, 1);
    assert!(!overlong.spend());
}

#[test]
fn lines_survive_any_split_and_report_what_is_overlong() {
    let mut lines = Lines::default();
    let mut seen = Vec::new();
    for byte in b"one\ntwo\n" {
        lines.feed(&[*byte], |line| seen.push(line.map(<[u8]>::to_vec)));
    }
    lines.feed(b"three\nfour\nfi", |line| seen.push(line.map(<[u8]>::to_vec)));
    lines.feed(b"ve\n", |line| seen.push(line.map(<[u8]>::to_vec)));
    lines.feed(&vec![b'x'; MAX_FRAME_BYTES + 1], |line| {
        seen.push(line.map(<[u8]>::to_vec));
    });
    lines.feed(b"tail\nsix\n", |line| seen.push(line.map(<[u8]>::to_vec)));
    let expected = [
        Some("one"),
        Some("two"),
        Some("three"),
        Some("four"),
        Some("five"),
        None,
        Some("six"),
    ];
    assert_eq!(seen, expected.map(|line| line.map(|text| text.as_bytes().to_vec())));
}
