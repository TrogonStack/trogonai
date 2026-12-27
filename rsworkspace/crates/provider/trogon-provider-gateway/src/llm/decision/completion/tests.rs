use super::completed;
use serde_json::{Value, json};

fn message() -> Value {
    json!({
        "type":"message", "id":"msg_1", "role":"assistant", "status":"completed",
        "content":[{"type":"output_text","text":" approve ✅\n","annotations":[]}]
    })
}

fn response() -> Value {
    json!({
        "object":"response", "id":"resp_1", "model":"gpt-4o-mini", "status":"completed",
        "error":null, "incomplete_details":null, "output":[message()]
    })
}

fn terminal(response: Value) -> String {
    let event = json!({"type":"response.completed","response":response});
    format!("event: response.completed\ndata: {event}\n\n")
}

#[tokio::test]
async fn terminal_message_preserves_the_exact_text_and_excludes_reasoning() {
    let mut snapshot = response();
    let reasoning = json!({"type":"reasoning","id":"rs_1","summary":[]});
    snapshot["output"] = json!([reasoning, message()]);
    let mut stream = String::from(": keepalive\n\n");
    for event in [
        json!({"type":"response.created","response":{"id":"resp_1","model":"gpt-4o-mini","status":"in_progress"}}),
        json!({"type":"response.in_progress","response":{"id":"resp_1","status":"in_progress"}}),
        json!({"type":"response.output_item.added","item":reasoning,"output_index":0}),
        json!({"type":"response.reasoning_summary_text.delta","delta":"summary"}),
        json!({"type":"response.output_item.done","item":reasoning,"output_index":0}),
        json!({"type":"response.output_item.added","output_index":1,
            "item":{"type":"message","id":"msg_1","role":"assistant","content":[],"status":"in_progress"}}),
        json!({"type":"response.content_part.added","part":{"type":"output_text","text":""}}),
        json!({"type":"response.output_text.delta","item_id":"msg_1","delta":" approve","sequence_number":7}),
        json!({"type":"response.output_text.delta","delta":" ✅\n","sequence_number":8}),
        json!({"type":"response.output_text.done","text":" approve ✅\n"}),
        json!({"type":"response.content_part.done","part":message()["content"][0]}),
        json!({"type":"response.output_item.done","item":message()}),
    ] {
        stream.push_str(&format!("data: {event}\n\n"));
    }
    stream.push_str(&terminal(snapshot));
    for ending in ["\n", "\r\n", "\r"] {
        let wire = format!("{stream}data: [DONE]\n\n").replace('\n', ending);
        let answer = completed(wire.as_bytes()).await.unwrap();
        assert_eq!(answer.output, " approve ✅\n");
        assert_eq!(answer.id, "resp_1");
        assert_eq!(answer.model, "gpt-4o-mini");
    }
    assert!(completed(terminal(response()).as_bytes()).await.is_some());
}

#[tokio::test]
async fn incomplete_ambiguous_and_non_text_answers_are_ineligible() {
    for (path, value) in [
        ("/id", json!("")),
        ("/model", Value::Null),
        ("/status", json!("failed")),
        ("/incomplete_details", json!({"reason":"max_output_tokens"})),
        ("/error", json!({"code":"error"})),
        ("/output", json!([])),
        ("/output", json!([message(), message()])),
        ("/output", json!([{"type":"function_call"}, message()])),
        ("/output/0/status", json!("incomplete")),
        ("/output/0/role", json!("user")),
        ("/output/0/content", json!([{"type":"refusal","refusal":"no"}])),
        (
            "/output/0/content",
            json!([{"type":"output_text","text":"a"},{"type":"output_text","text":"b"}]),
        ),
        ("/output/0/content/0/text", json!(" \n")),
    ] {
        let mut snapshot = response();
        *snapshot.pointer_mut(path).unwrap() = value;
        assert!(completed(terminal(snapshot).as_bytes()).await.is_none(), "{path}");
    }
}

#[tokio::test]
async fn failed_or_conflicting_stream_cannot_be_rescued_by_a_final_snapshot() {
    let end = terminal(response());
    for event in [
        json!({"type":"response.failed"}),
        json!({"type":"response.incomplete"}),
        json!({"type":"response.cancelled"}),
        json!({"type":"error"}),
        json!({"type":"response.created","response":{"id":"resp_other"}}),
        json!({"type":"response.created","response":{"model":"other"}}),
        json!({"type":"response.refusal.delta","delta":"no"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call"}}),
        json!({"type":"response.output_text.delta","delta":"deny"}),
        json!({"type":"response.output_text.done","text":"deny"}),
        json!({"type":"response.output_text.done","text":" approve ✅\n","output_index":1}),
        json!({"type":"response.output_text.done","text":" approve ✅\n","item_id":"msg_other"}),
    ] {
        let prefix = format!("data: {event}\n\n");
        assert!(completed(prefix.as_bytes()).await.is_none());
        assert!(completed(format!("{prefix}{end}").as_bytes()).await.is_none());
    }
}

#[tokio::test]
async fn reject_truncation_duplicate_fields_event_mismatch_and_any_trailing_event() {
    let end = terminal(response());
    let done = "data: [DONE]\n\n";
    for wire in [
        done.to_owned(),
        end.trim_end().to_owned(),
        end.replacen("event: response.completed", "event: error", 1),
        end.replace(r#""id":"resp_1""#, r#""id":"resp_other","id":"resp_1""#),
        format!("{end}{end}"),
        format!("{end}{done}{done}"),
        format!("{end}data: {{"),
        format!("{end}data: {{\"type\":\"error\"}}\n\n"),
        format!("{done}{end}"),
    ] {
        assert!(completed(wire.as_bytes()).await.is_none());
    }
}
