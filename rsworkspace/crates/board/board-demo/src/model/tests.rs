use serde_json::json;

use super::*;

const TASK: &str = "Report the codename. Task id: demo-run-01abc.";

fn tools() -> Value {
    json!([{ "type": "function", "function": { "name": "read_file" } }])
}

#[test]
fn first_turn_reads_the_notes_when_read_file_is_offered() {
    let request = json!({ "messages": [{ "role": "user", "content": TASK }], "tools": tools() });
    assert_eq!(reply(&request), Reply::ReadNotes);
}

#[test]
fn the_answer_quotes_the_nonce_and_the_codename_from_the_tool_result() {
    let request = json!({ "tools": tools(), "messages": [
        { "role": "user", "content": [{ "type": "text", "text": TASK }] },
        { "role": "assistant", "tool_calls": [] },
        { "role": "tool", "content": "1\t# Notes\n2\tcodename: cobalt-42\n" },
    ] });
    assert_eq!(
        reply(&request),
        Reply::Answer("Task demo-run-01abc is done. NOTES.md says the release codename is cobalt-42.".into())
    );
}

#[test]
fn without_file_tools_the_answer_still_carries_the_nonce() {
    let request = json!({ "messages": [{ "role": "user", "content": TASK }] });
    let Reply::Answer(text) = reply(&request) else {
        panic!("no tools means an answer")
    };
    assert!(text.contains("demo-run-01abc"), "{text}");
}

#[test]
fn a_prompt_without_a_nonce_gets_no_nonce_back() {
    let request = json!({ "messages": [{ "role": "user", "content": "hello" }], "tools": tools() });
    let Reply::Answer(text) = reply(&request) else {
        panic!("no task means an answer")
    };
    assert!(!text.contains(NONCE_PREFIX), "{text}");
}

#[test]
fn sse_bodies_end_with_done_and_name_their_finish() {
    let call = sse_body(&Reply::ReadNotes).unwrap();
    assert!(call.contains("\"finish_reason\":\"tool_calls\""), "{call}");
    assert!(call.ends_with("data: [DONE]\n\n"));
    let answer = sse_body(&Reply::Answer("ok".into())).unwrap();
    assert!(answer.contains("\"finish_reason\":\"stop\""), "{answer}");
}
