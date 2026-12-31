//! Non-streaming Responses for a hosted proxy. Validate the full batch before announcing a tool.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(serde_json_macro, reason = "Responses events preserve a dynamic upstream envelope.")
)]

use std::collections::HashSet;

use futures_util::{StreamExt, stream};
use serde::Serialize;
use serde_json::Value;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, ResponseCompletion};

use super::constants::MAX_BODY_BYTES;
use super::failure;
use crate::jsonrpc::ProviderFailure;

pub(super) async fn send<T: HttpTransport>(
    inner: &T,
    mut request: HttpRequest,
    completion: ResponseCompletion,
    observe: impl FnOnce(Result<&Value, ProviderFailure>) + Send,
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
        if chunk.len() > MAX_BODY_BYTES - body.len() {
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

#[derive(Serialize)]
struct IncompleteDetails {
    reason: &'static str,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "function_call")]
struct FunctionCallStart<'a> {
    id: &'a str,
    call_id: &'a str,
    name: &'a str,
    arguments: &'static str,
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum ResponseEvent<'a> {
    #[serde(rename = "response.output_item.added")]
    Added {
        output_index: usize,
        item: FunctionCallStart<'a>,
    },
    #[serde(rename = "response.output_item.done")]
    Done { output_index: usize, item: &'a Value },
    #[serde(rename = "response.completed")]
    Completed { response: &'a Value },
    #[serde(rename = "response.failed")]
    Failed { response: &'a Value },
    #[serde(rename = "response.incomplete")]
    Incomplete { response: &'a Value },
}

impl ResponseEvent<'_> {
    fn append(&self, events: &mut String) -> Option<()> {
        events.push_str("data: ");
        events.push_str(&serde_json::to_string(self).ok()?);
        events.push_str("\n\n");
        Some(())
    }
}

fn events(mut response: Value, observe: impl FnOnce(Result<&Value, ProviderFailure>)) -> Option<String> {
    identifier(&response["id"])?;
    let mut events = String::new();
    match response["status"].as_str()? {
        "completed" if response["error"].is_null() && response["incomplete_details"].is_null() => {
            let output = response["output"].as_array()?;
            if completed_output(output)? {
                response["status"] = Value::from("incomplete");
                response["incomplete_details"] = serde_json::to_value(IncompleteDetails {
                    reason: "content_filter",
                })
                .ok()?;
            } else {
                // The reducer needs a call start before final arguments. Emit messages in
                // provider order so a lead spoken before a tool still precedes that tool.
                for (index, item) in output.iter().enumerate() {
                    if item["type"] == "function_call" {
                        ResponseEvent::Added {
                            output_index: index,
                            item: FunctionCallStart {
                                id: item["id"].as_str()?,
                                call_id: item["call_id"].as_str()?,
                                name: item["name"].as_str()?,
                                arguments: "",
                            },
                        }
                        .append(&mut events)?;
                    }
                    ResponseEvent::Done {
                        output_index: index,
                        item,
                    }
                    .append(&mut events)?;
                }
                observe(Ok(&response));
            }
        }
        "failed" => observe(Err(failure::reported(&response)?)),
        "incomplete" => {}
        _ => return None,
    }
    response["output"] = Value::Array(Vec::new());
    let terminal = match response["status"].as_str()? {
        "completed" => ResponseEvent::Completed { response: &response },
        "failed" => ResponseEvent::Failed { response: &response },
        "incomplete" => ResponseEvent::Incomplete { response: &response },
        _ => return None,
    };
    terminal.append(&mut events)?;
    Some(events)
}

#[cfg(test)]
mod tests;
