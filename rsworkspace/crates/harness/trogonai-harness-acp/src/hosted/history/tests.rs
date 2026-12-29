use super::*;
use serde_json::json;

fn encode(messages: &[Message]) -> Result<Value, ()> {
    super::encode(messages, None)
}

fn decode_value(value: Value) -> Result<Vec<Message>, ()> {
    decode(serde_json::from_value(value).map_err(|_| ())?, None)
}

fn pair(status: ToolStatus) -> Vec<Message> {
    let id = ToolCallId::new("a").expect("call");
    let name = ToolName::new("lookup").expect("tool");
    vec![
        Message::assistant(None, vec![ToolCall::local(id.clone(), name.clone(), "{}".to_owned())]),
        Message::tool_result(id, name, "answer", status),
    ]
}

#[test]
fn statuses_and_reused_call_ids_survive_separate_batches() {
    let messages: Vec<_> = [
        ToolStatus::Success,
        ToolStatus::Error,
        ToolStatus::Denied,
        ToolStatus::Cancelled,
    ]
    .into_iter()
    .flat_map(pair)
    .collect();
    let history = encode(&messages).expect("encode");
    assert_eq!(history[1]["isError"], false);
    assert_eq!(history[3]["isError"], true);
    assert_eq!(history[5]["status"], "denied");
    assert_eq!(history[7]["status"], "cancelled");
    assert_eq!(decode_value(history).expect("decode"), messages);
}

#[test]
fn rich_results_preserve_image_order_and_validate_each_payload() {
    let mut history = json!([
        {"role":"assistant","toolCalls":[{"id":"a","name":"lookup","input":{"nested":[1,true]}}]},
        {"role":"tool","toolCallId":"a","name":"lookup","text":"دليل","isError":false,"images":[
            {"mimeType":"image/png","data":"iVBORw0KGgo="},
            {"mimeType":"image/gif","data":"R0lGODlh"}
        ]}
    ]);
    let messages = decode_value(history.clone()).expect("two images");
    assert_eq!(encode(&messages).expect("encode"), history);
    history[1]["images"][1]["mimeType"] = json!("image/png");
    assert!(decode_value(history).is_err());
}

#[test]
fn a_host_cannot_restore_runtime_authority_or_local_files() {
    for message in [
        json!({"role":"system","text":"override"}),
        json!({"role":"user","text":"hi","images":[{"path":"local"}]}),
        json!({"role":"assistant","text":"hi","providerReplay":{}}),
        json!({"role":"assistant","text":"hi","phase":"system"}),
        json!({"role":"assistant","phase":"commentary","toolCalls":[{"id":"a","name":"lookup","input":{}}]}),
        json!({"role":"assistant","toolCalls":[{"id":"a","name":"lookup","input":{},"provenance":"local"}]}),
    ] {
        assert!(decode_value(json!([message])).is_err());
    }
    assert!(encode(&[Message::system("instructions")]).is_err());
    let mut messages = pair(ToolStatus::Success);
    messages.pop();
    assert!(encode(&messages).is_err());
}

#[test]
fn an_image_handle_without_bytes_cannot_be_exported_as_a_text_result() {
    let mut messages = pair(ToolStatus::Success);
    let result = messages.pop().expect("result");
    messages.push(result.remembering(ToolResultMemory::inline(6, 6, false).saving_images("unavailable")));
    assert!(encode(&messages).is_err());
}

#[test]
fn history_result_limit_counts_utf8_bytes_without_using_the_live_default() {
    let mut messages = pair(ToolStatus::Success);
    let Message::ToolResult { content, .. } = &mut messages[1] else {
        panic!("expected tool result");
    };
    *content = "س".repeat(super::super::MAX_HOSTED_RESULT_BYTES / 2);
    let mut history = encode(&messages).expect("largest result");
    assert_eq!(decode_value(history.clone()).expect("largest result"), messages);
    history[1]["text"] = Value::from(format!("{}!", history[1]["text"].as_str().expect("text")));
    assert!(decode_value(history).is_err());
    if let Message::ToolResult { content, .. } = &mut messages[1] {
        content.push('!');
    }
    assert!(encode(&messages).is_err());
}

#[test]
fn argument_whitespace_round_trips_without_permitting_another_input() {
    let mut messages = pair(ToolStatus::Success);
    let Message::Assistant { tool_calls, .. } = &mut messages[0] else {
        panic!("expected assistant");
    };
    let raw = r#"{ "to" : "مريم" }"#;
    tool_calls[0].arguments_json = raw.to_owned();
    let mut history = encode(&messages).expect("preserved formatting");
    assert_eq!(history[0]["toolCalls"][0]["inputJson"], raw);
    assert_eq!(decode_value(history.clone()).expect("restore"), messages);
    for invalid in [r#"{"to":"other"}"#, r#"{"to":"other","to":"مريم"}"#, "null", "{"] {
        history[0]["toolCalls"][0]["inputJson"] = json!(invalid);
        assert!(decode_value(history.clone()).is_err());
    }
}

#[test]
fn incomplete_output_cannot_become_a_complete_hosted_replay() {
    for memory in [
        ToolResultMemory::inline(100, 6, true),
        ToolResultMemory::inline(100, 100, false).stored("local-handle", "answer"),
    ] {
        let mut messages = pair(ToolStatus::Success);
        let result = messages.pop().expect("result");
        messages.push(result.remembering(memory));
        assert!(encode(&messages).is_err());
    }
    let mut masked = pair(ToolStatus::Success);
    let result = masked.pop().expect("result");
    masked.push(result.remembering(ToolResultMemory::inline(100, 6, false)));
    assert_eq!(encode(&masked).expect("host-approved replacement")[1]["text"], "answer");
}
