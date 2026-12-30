//! Wire peer for the scripts defined by recorder/provider.py. Construct
//! actual event-stream bytes so the gateway handles all completion states.
use std::fmt::Write;

use serde_json::{Value, json};
use trogonai_harness_host::http::{HttpError, HttpResponse};

fn reply(status: u16, mime: &str, bytes: String) -> HttpResponse {
    HttpResponse {
        status,
        headers: [("content-type".to_owned(), mime.to_owned())].into(),
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes.into()) })),
    }
}

pub(super) fn exhausted() -> HttpResponse {
    json_reply(
        409,
        json!({"error":{
            "code":"script_exhausted","message":"no scripted reply remains"
        }}),
    )
}

fn json_reply(status: u16, mut value: Value) -> HttpResponse {
    reply(
        status,
        "application/json",
        super::sorted::encode(&mut value, false),
    )
}

fn message(id: usize, text: &Value) -> Value {
    json!({
        "type":"message",
        "id":format!("msg_{id}"),
        "role":"assistant",
        "status":"completed",
        "content":[{"type":"output_text","text":text.as_str().unwrap_or_default(),"annotations":[]}]
    })
}

fn call(id: impl std::fmt::Display, item: &Value) -> Value {
    let args = match &item["arguments"] {
        Value::String(text) => text.clone(),
        Value::Null => "{}".into(),
        value => super::sorted::encode(&mut value.clone(), false),
    };
    json!({
        "type":"function_call", "id":format!("fc_{id}"), "call_id":format!("call_{id}"),
        "name":item["name"].as_str().unwrap_or("bash"), "arguments":args,"status":"completed"
    })
}

fn output(index: usize, item: &Value) -> Result<Vec<Value>, HttpError> {
    let invalid = || HttpError::InvalidRequest("invalid fixture reply".into());
    let mut items = Vec::new();
    match item["type"].as_str().unwrap_or("message") {
        "empty" => (),
        "message" => items.push(message(index, &item["text"])),
        "cutoff" => {
            let mut part = message(index, &item["text"]);
            part["status"] = "incomplete".into();
            items.push(part);
        }
        "function_call" => {
            if let Some(prefix) = item.get("prefix") {
                items.push(message(index, prefix));
            }
            items.push(call(index, item));
        }
        "function_calls" => {
            for (n, action) in item["calls"]
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .enumerate()
            {
                items.push(call(format!("{index}_{n}"), action));
            }
        }
        _ => return Err(invalid()),
    }
    Ok(items)
}

fn stream(events: Vec<Value>) -> HttpResponse {
    let mut body = String::new();
    for (n, mut event) in events.into_iter().enumerate() {
        event["sequence_number"] = n.into();
        let data = super::sorted::encode(&mut event, false);
        let kind = event["type"].as_str().unwrap_or_default();
        let _ = write!(body, "event: {kind}\ndata: {data}\n\n");
    }
    reply(200, "text/event-stream", body)
}

pub(super) fn response(index: usize, item: &Value, model: &str) -> Result<HttpResponse, HttpError> {
    let id = format!("resp_{index}");
    if item["type"] == "http_error" || item["type"] == "error" {
        let error = json!({
            "code":item["code"].as_str().unwrap_or("server_error"),
            "message":item["message"].as_str().unwrap_or("synthetic provider failure"),
            "type":item["error_type"].as_str().unwrap_or("server_error")
        });
        if item["type"] == "http_error" {
            let status = u16::try_from(item["status"].as_u64().unwrap_or(500))
                .map_err(|_| HttpError::InvalidRequest("invalid HTTP status".into()))?;
            return Ok(json_reply(status, json!({"error":error})));
        }
        let mut response = json!({"id":id,"object":"response","created_at":0,"status":"in_progress",
            "output":[],"error":null,"usage":null});
        let created = json!({"type":"response.created","response":response});
        response["error"] = error;
        response["status"] = "failed".into();
        return Ok(stream(vec![
            created,
            json!({"type":"response.failed","response":response}),
        ]));
    }

    let mut response = json!({
        "id":id, "object":"response", "created_at":0, "model":model, "error":null,
        "status":"in_progress","usage":null,"output":[],"incomplete_details":null
    });
    let status = if item["type"] == "cutoff" {
        response["incomplete_details"] = json!({"reason":"max_output_tokens"});
        "incomplete"
    } else {
        "completed"
    };
    let mut events = vec![
        json!({"type":"response.created","response":response}),
        json!({"type":"response.in_progress","response":response}),
    ];
    let parts = output(index, item)?;
    for (n, part) in parts.iter().enumerate() {
        let is_call = part["type"] == "function_call";
        let mut added = part.clone();
        added["status"] = "in_progress".into();
        if is_call {
            added["arguments"] = "".into();
        } else {
            added["content"] = json!([]);
        }
        events.push(json!({"type":"response.output_item.added","output_index":n,"item":added}));
        if is_call {
            events.push(json!({
                "type":"response.function_call_arguments.delta","output_index":n,
                "item_id":part["id"],"delta":part["arguments"]
            }));
            events.push(json!({
                "type":"response.function_call_arguments.done","output_index":n,
                "item_id":part["id"],"arguments":part["arguments"]
            }));
        } else {
            events.push(json!({
                "type":"response.output_text.delta","output_index":n,
                "item_id":part["id"],"content_index":0,"delta":part["content"][0]["text"]
            }));
        }
        events.push(json!({"type":"response.output_item.done","output_index":n,"item":part}));
    }
    let tokens = item["input_tokens"].as_u64().unwrap_or(8);
    response["status"] = status.into();
    response["usage"] = json!({
        "input_tokens":tokens, "output_tokens":2,"total_tokens":tokens.saturating_add(2),
        "input_tokens_details":{"cached_tokens":0},"output_tokens_details":{"reasoning_tokens":0}
    });
    response["output"] = parts.into();
    events.push(json!({"type":format!("response.{status}"),"response":response}));
    Ok(stream(events))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_keep_the_original_response_index_and_sorted_arguments() {
        let replies = json!({"type":"function_calls","calls":[
            {"type":"function_call","name":"read","arguments":{"path":"a","offset":2}},
            {"type":"function_call","name":"read","arguments":{"path":"b"}}
        ]});
        let parts = output(5, &replies).unwrap();
        assert_eq!(parts[0]["call_id"], "call_5_0");
        assert_eq!(parts[0]["arguments"], r#"{"offset":2,"path":"a"}"#);
        assert_eq!(parts[1]["id"], "fc_5_1");
    }
}
