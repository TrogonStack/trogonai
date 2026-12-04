use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

const COMMAND: &str = "while true; do echo labs7; sleep 1; done";

fn runtime_context() -> Vec<Message> {
    vec![Message::system(format!(
        "Runtime context: {NON_LIVE_HISTORY_MARKER}. Treat these as terminal historical records, not running tasks.\n- command={COMMAND}; log=/tmp/labs7.log; state=dead\nFor any listed command, answer liveness questions from this state; do not assume it is still running or reuse it as a live background task. Restart a listed command only if the user explicitly asks."
    ))]
}

fn terminal_call(arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new("terminal").expect("a tool name"),
        arguments_json.to_owned(),
    )
}

fn start_call() -> ToolCall {
    terminal_call(&format!(r#"{{"action":"start","command":"{COMMAND}"}}"#))
}

fn blocked(messages: &[Message], call: &ToolCall, prompt: &str) -> Option<String> {
    blocked_non_live_background_restart(messages, call, prompt, &Tracer::disabled())
}

#[test]
fn a_dead_command_is_answered_from_its_record_rather_than_started_again() {
    let refusal = blocked(&runtime_context(), &start_call(), "is it still running?").expect("a refusal");
    assert!(refusal.contains(COMMAND));
    assert!(refusal.contains("log=/tmp/labs7.log"));
    assert!(refusal.contains("state=dead"));
}

#[test]
fn a_person_who_asked_for_the_restart_gets_it() {
    assert!(blocked(&runtime_context(), &start_call(), "please restart it").is_none());
    assert!(blocked(&runtime_context(), &start_call(), "run it again").is_none());
    assert!(blocked(&runtime_context(), &start_call(), "launch the server").is_none());
}

#[test]
fn a_person_who_asked_for_no_restart_is_taken_at_their_word() {
    for prompt in [
        "is it still running? do not run or restart it",
        "check the log without restarting it",
        "answer from the log, don't start it",
    ] {
        assert!(blocked(&runtime_context(), &start_call(), prompt).is_some(), "{prompt}");
    }
}

#[test]
fn a_word_inside_another_word_is_not_a_request() {
    assert!(blocked(&runtime_context(), &start_call(), "it restarted itself").is_some());
}

#[test]
fn the_request_is_read_whatever_case_it_was_typed_in() {
    assert!(blocked(&runtime_context(), &start_call(), "Please RESTART it").is_none());
    assert!(blocked(&runtime_context(), &start_call(), "DO NOT RESTART it").is_some());
}

#[test]
fn a_call_that_is_not_starting_anything_is_left_alone() {
    let exec = terminal_call(&format!(r#"{{"action":"exec","command":"{COMMAND}"}}"#));
    assert!(blocked(&runtime_context(), &exec, "is it still running?").is_none());
}

#[test]
fn a_call_to_another_tool_is_left_alone() {
    let other = ToolCall::local(
        ToolCallId::new("z-call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        r#"{"action":"start","command":"whatever"}"#.to_owned(),
    );
    assert!(blocked(&runtime_context(), &other, "is it still running?").is_none());
}

#[test]
fn arguments_that_are_not_json_start_nothing() {
    assert!(blocked(&runtime_context(), &terminal_call("not json"), "check it").is_none());
    assert!(blocked(&runtime_context(), &terminal_call("{}"), "check it").is_none());
    assert!(blocked(&runtime_context(), &terminal_call(r#"{"action":"start"}"#), "check it").is_none());
}

#[test]
fn a_command_nobody_recorded_is_started_as_asked() {
    let other = terminal_call(r#"{"action":"start","command":"echo hello"}"#);
    assert!(blocked(&runtime_context(), &other, "is it still running?").is_none());
}

#[test]
fn only_the_message_carrying_the_record_is_read() {
    let messages = vec![Message::system(format!(
        "- command={COMMAND}; log=/tmp/labs7.log; state=dead"
    ))];
    assert!(blocked(&messages, &start_call(), "is it still running?").is_none());
}

#[test]
fn a_record_the_person_wrote_is_not_the_runtime_context() {
    let messages = vec![Message::user(format!(
        "Runtime context: {NON_LIVE_HISTORY_MARKER}.\n- command={COMMAND}; log=/tmp/labs7.log; state=dead"
    ))];
    assert!(blocked(&messages, &start_call(), "is it still running?").is_none());
}

#[test]
fn the_right_line_is_read_out_of_a_record_holding_several() {
    let messages = vec![Message::system(format!(
        "Runtime context: {NON_LIVE_HISTORY_MARKER}.\n- command=echo one; log=/tmp/one.log; state=exited\n- command={COMMAND}; log=/tmp/labs7.log; state=dead\n- command=echo three; log=/tmp/three.log; state=killed"
    ))];
    let refusal = blocked(&messages, &start_call(), "is it still running?").expect("a refusal");
    assert!(refusal.contains("log=/tmp/labs7.log"));
    assert!(!refusal.contains("/tmp/one.log"));
}

#[test]
fn a_record_missing_its_shape_records_nothing() {
    let messages = vec![Message::system(format!(
        "Runtime context: {NON_LIVE_HISTORY_MARKER}.\n- command={COMMAND}\n"
    ))];
    assert!(blocked(&messages, &start_call(), "is it still running?").is_none());
}

#[test]
fn the_refusal_is_recorded_where_background_work_is_traced() {
    let sink = std::sync::Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    blocked_non_live_background_restart(&runtime_context(), &start_call(), "is it still running?", &tracer)
        .expect("a refusal");
    let written = sink.written();
    assert!(written.contains("[background]"));
    assert!(written.contains("state=dead log=/tmp/labs7.log"));
}
