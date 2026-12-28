//! Non-streaming Responses for a hosted proxy. Validate the full batch before announcing a tool.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(serde_json_macro, reason = "Responses events preserve a dynamic upstream envelope.")
)]

use std::collections::HashSet;

use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, ResponseCompletion};

// Leave room for event framing inside the Responses reducer's 32 MiB event limit.
mod constants;

pub(super) async fn send<T: HttpTransport>(
    inner: &T,
    mut request: HttpRequest,
    completion: ResponseCompletion,
    observe: impl FnOnce(&Value) + Send,
) -> Result<HttpResponse, HttpError> {
    let invalid = || HttpError::InvalidRequest("expected a hosted Responses request".into());
    let mut payload: Value =
        serde_json::from_slice(request.body.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?;
    payload
        .as_object_mut()
        .ok_or_else(invalid)?
        .insert("stream".into(), Value::Bool(false));
    request.body = Some(serde_json::to_vec(&payload).map_err(|_| invalid())?.into());
    request.headers.remove("content-length");
    request.headers.insert("accept".into(), "application/json".into());

    let mut response = inner.send_with_completion(request, completion).await?;
    if !response.is_success() {
        return Ok(response);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.body.next().await {
        let chunk = chunk.map_err(|error| match error {
            HttpError::Cancelled | HttpError::Timeout | HttpError::StreamStalled => error,
            _ => unknown(),
        })?;
        if chunk.len() > constants::MAX_BODY_BYTES - body.len() {
            return Err(unknown());
        }
        body.extend_from_slice(&chunk);
    }
    if !std::str::from_utf8(&body).is_ok_and(trogonai_harness_types::json::is_strict_document) {
        return Err(unknown());
    }
    let envelope = serde_json::from_slice(&body).map_err(|_| unknown())?;
    let events = events(envelope, observe).ok_or_else(unknown)?;
    response.headers.remove("content-length");
    response
        .headers
        .insert("content-type".into(), "text/event-stream".into());
    response.body = Box::pin(stream::once(async move { Ok(events.into()) }));
    Ok(response)
}

fn unknown() -> HttpError {
    HttpError::Transport {
        message: "invalid or incomplete hosted Responses result".into(),
        possibly_delivered: true,
    }
}

fn identifier(field: &Value) -> Option<&str> {
    field
        .as_str()
        .filter(|value| !value.is_empty() && !value.contains(char::is_whitespace) && !value.contains(char::is_control))
}

fn completed_output(output: &[Value]) -> Option<bool> {
    let mut item_ids = HashSet::new();
    let mut call_ids = HashSet::new();
    let mut refused = false;
    let mut answered = false;
    for item in output {
        if !item_ids.insert(identifier(&item["id"])?) || item.get("status").is_some_and(|status| status != "completed")
        {
            return None;
        }
        match item["type"].as_str()? {
            "function_call" => {
                identifier(&item["name"])?;
                if !call_ids.insert(identifier(&item["call_id"])?)
                    || !trogonai_harness_types::json::is_strict_document(item["arguments"].as_str()?)
                    || !serde_json::from_str::<Value>(item["arguments"].as_str()?)
                        .ok()?
                        .is_object()
                {
                    return None;
                }
                answered = true;
            }
            "message" if item["role"] == "assistant" => {
                let content = item["content"].as_array().filter(|parts| !parts.is_empty())?;
                for part in content {
                    match part["type"].as_str()? {
                        "output_text" if part["text"].is_string() => answered = true,
                        "refusal" if part["refusal"].is_string() => refused = true,
                        _ => return None,
                    }
                }
            }
            "reasoning" => {}
            _ => return None,
        }
    }
    (answered || refused).then_some(refused)
}

fn events(mut response: Value, observe: impl FnOnce(&Value)) -> Option<String> {
    identifier(&response["id"])?;
    let mut events = String::new();
    match response["status"].as_str()? {
        "completed" if response["error"].is_null() && response["incomplete_details"].is_null() => {
            let output = response["output"].as_array()?;
            if completed_output(output)? {
                response["status"] = json!("incomplete");
                response["incomplete_details"] = json!({"reason":"content_filter"});
                response["output"] = json!([]);
            } else {
                // The reducer needs a call start before final arguments. Emit messages in
                // provider order so a lead spoken before a tool still precedes that tool.
                for (index, item) in output.iter().enumerate() {
                    if item["type"] == "function_call" {
                        let added = json!({"type":"response.output_item.added","output_index":index,
                            "item":{"type":"function_call","id":item["id"],"call_id":item["call_id"],"name":item["name"],"arguments":""}});
                        events.push_str(&format!("data: {added}\n\n"));
                    }
                    let done = json!({"type":"response.output_item.done","output_index":index,"item":item});
                    events.push_str(&format!("data: {done}\n\n"));
                }
                observe(&response);
                response["output"] = json!([]);
            }
        }
        "failed" | "incomplete" => response["output"] = json!([]),
        _ => return None,
    }
    let terminal = json!({"type":format!("response.{}",response["status"].as_str()?), "response":response});
    events.push_str(&format!("data: {terminal}\n\n"));
    Some(events)
}

#[cfg(test)]
mod tests;
