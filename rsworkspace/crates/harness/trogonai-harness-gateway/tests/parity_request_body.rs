#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Replays `tests/parity/request_body.json` through the port.
//!
//! The builders that take a deadline, a cancel flag, or verified image bytes
//! are not in this fixture. Two recorded differences are pinned below: the
//! reference refuses history that is not a finished tool exchange, and it
//! rewrites a tool-call id that is not safe on the wire. The port writes the
//! exchange and sends the id it was given.

use serde_json::Value;
use trogonai_harness_contracts::provider::ProviderOptions;
use trogonai_harness_contracts::{
    PermissionTarget, ProviderRequest, RequestOptions, ToolChoice, ToolRisk, ToolSpec, VerifiedImages,
};
use trogonai_harness_gateway::{MalformedRequestError, portable_tool_call_id, request_body};
use trogonai_harness_types::{EffortName, Message, ModelId, ToolCall, ToolCallId, ToolName, ToolStatus};

const FIXTURE: &str = include_str!("parity/request_body.json");

#[test]
fn gateway_request_bodies_match_the_conformance_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture json");
    let cases = fixture["cases"].as_array().expect("cases");
    assert!(!cases.is_empty());

    for (index, case) in cases.iter().enumerate() {
        assert_case(index, case);
    }
}

fn assert_case(index: usize, case: &Value) {
    let actual = request_body(&turn(case));
    if let Some(name) = case.get("error_name").and_then(Value::as_str) {
        assert_eq!(name, "InvalidGatewayHistory", "case {index}");
        assert_reference_refused(index, case, actual);
        return;
    }

    let output = case["output"].as_str().expect("a body");
    let mut expected: Value = serde_json::from_str(output).expect("reference body is json");
    let body = actual.unwrap_or_else(|error| panic!("case {index}: request fixture was refused: {error}"));
    let mut parsed: Value = serde_json::from_str(&body).expect("port body is json");

    if rewrites_call_ids(case) {
        for id in source_ids(case) {
            if portable_tool_call_id(&id) {
                continue;
            }
            assert!(
                body.contains(&id),
                "case {index}: port stopped sending the source id {id}"
            );
            assert!(
                !output.contains(&id),
                "case {index}: reference stopped rewriting the source id {id}"
            );
        }
        blank_tool_call_ids(&mut expected);
        blank_tool_call_ids(&mut parsed);
    }

    assert_eq!(parsed, expected, "case {index}");
}

/// Arguments that are not JSON are refused on their own, as
/// [`MalformedRequestError::ToolCallArguments`], because splicing them would make the whole body
/// unreadable.
fn assert_reference_refused(index: usize, case: &Value, actual: Result<String, MalformedRequestError>) {
    if arguments_are_not_json(case) {
        assert!(
            matches!(actual, Err(MalformedRequestError::ToolCallArguments { .. })),
            "case {index}: port did not name the call whose arguments are not JSON: {actual:?}"
        );
        return;
    }

    let body = actual.unwrap_or_else(|error| panic!("case {index}: history fixture was refused: {error}"));
    let parsed: Value = serde_json::from_str(&body).expect("port body is json");
    let prompt = parsed["prompt"].as_array().expect("prompt");
    let roles = roles(case);

    if roles.first() == Some(&"tool") {
        assert_eq!(prompt[0]["role"], "tool", "case {index}");
        return;
    }
    if roles.last() == Some(&"system") && roles.len() > 1 {
        assert_eq!(prompt.last().expect("a message")["role"], "system", "case {index}");
        return;
    }
    assert_eq!(prompt.len(), 1, "case {index}");
    assert_eq!(prompt[0]["content"][0]["type"], "tool-call", "case {index}");
}

fn turn(case: &Value) -> ProviderRequest {
    let options = RequestOptions {
        max_output_tokens: case
            .get("max_output_tokens")
            .and_then(Value::as_u64)
            .map(|limit| u32::try_from(limit).expect("a token limit")),
        provider: ProviderOptions {
            reasoning: case
                .get("reasoning")
                .and_then(Value::as_str)
                .map(|effort| EffortName::new(effort).expect("an effort")),
            fast: flag(case, "fast"),
            prompt_caching: flag(case, "prompt_caching"),
            parallel_tool_calls: case.get("parallel_tool_calls").and_then(Value::as_bool),
            ..ProviderOptions::default()
        },
        ..Default::default()
    };

    ProviderRequest {
        model: ModelId::new("anthropic/claude-sonnet-4").expect("a model"),
        messages: messages(case),
        tools: tools(case),
        selected_dynamic: Vec::new(),
        tool_choice: tool_choice(case),
        options,
        images: VerifiedImages::none(),
    }
}

fn messages(case: &Value) -> Vec<Message> {
    case["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(message)
        .collect()
}

fn message(value: &Value) -> Message {
    let content = value.get("content").and_then(Value::as_str);
    let feedback = value
        .get("permission_feedback")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if feedback {
        return Message::PermissionFeedback {
            content: content.unwrap_or("").to_owned(),
            tool_call_id: value
                .get("tool_call_id")
                .and_then(Value::as_str)
                .map(|id| ToolCallId::new(id).expect("an id")),
        };
    }

    match value["role"].as_str().expect("a role") {
        "system" => Message::system(content.unwrap_or("")),
        "user" => Message::user(content.unwrap_or("")),
        "assistant" => Message::assistant(content.map(str::to_owned), tool_calls(value)),
        "tool" => Message::ToolResult {
            tool_call_id: ToolCallId::new(value["tool_call_id"].as_str().expect("an id")).expect("an id"),
            tool_name: ToolName::new(value["tool_name"].as_str().expect("a name")).expect("a name"),
            content: content.unwrap_or("").to_owned(),
            status: ToolStatus::Success,
            memory: None,
            created_at: None,
        },
        other => panic!("unknown role {other}"),
    }
}

fn tool_calls(value: &Value) -> Vec<ToolCall> {
    if let Some(calls) = value.get("calls").and_then(Value::as_array) {
        return calls.iter().map(tool_call).collect();
    }
    value
        .get("arguments_json")
        .and_then(Value::as_str)
        .map(|arguments| {
            vec![ToolCall::local(
                ToolCallId::new(value["tool_call_id"].as_str().expect("an id")).expect("an id"),
                ToolName::new(value["tool_name"].as_str().expect("a name")).expect("a name"),
                arguments.to_owned(),
            )]
        })
        .unwrap_or_default()
}

fn tool_call(value: &Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(value["id"].as_str().expect("an id")).expect("an id"),
        ToolName::new(value["name"].as_str().expect("a name")).expect("a name"),
        value["arguments_json"].as_str().expect("arguments").to_owned(),
    )
}

fn tools(case: &Value) -> Vec<ToolSpec> {
    let declared: Value = serde_json::from_str(case["tools_json"].as_str().expect("tools")).expect("tools json");
    declared
        .as_array()
        .expect("a tool array")
        .iter()
        .map(|tool| ToolSpec {
            name: ToolName::new(tool["name"].as_str().expect("a name")).expect("a name"),
            description: tool["description"].as_str().expect("a description").to_owned(),
            input_schema: tool["inputSchema"].clone(),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        })
        .collect()
}

fn tool_choice(case: &Value) -> ToolChoice {
    match case.get("tool_choice").and_then(Value::as_str) {
        None | Some("auto") => ToolChoice::Auto,
        Some("none") => ToolChoice::None,
        Some("required") => ToolChoice::Required,
        Some(other) => panic!("unknown tool choice {other}"),
    }
}

fn flag(case: &Value, name: &str) -> bool {
    case.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn roles(case: &Value) -> Vec<&str> {
    case["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["role"].as_str().expect("a role"))
        .collect()
}

fn arguments_are_not_json(case: &Value) -> bool {
    case["messages"].as_array().expect("messages").iter().any(|message| {
        message
            .get("arguments_json")
            .and_then(Value::as_str)
            .is_some_and(|arguments| serde_json::from_str::<Value>(arguments).is_err())
            || message.get("calls").and_then(Value::as_array).is_some_and(|calls| {
                calls
                    .iter()
                    .any(|call| serde_json::from_str::<Value>(call["arguments_json"].as_str().unwrap_or("")).is_err())
            })
    })
}

fn rewrites_call_ids(case: &Value) -> bool {
    source_ids(case).into_iter().any(|id| !portable_tool_call_id(&id))
}

fn source_ids(case: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    for message in case["messages"].as_array().expect("messages") {
        if let Some(id) = message.get("tool_call_id").and_then(Value::as_str) {
            ids.push(id.to_owned());
        }
        if let Some(calls) = message.get("calls").and_then(Value::as_array) {
            for call in calls {
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    ids.push(id.to_owned());
                }
            }
        }
    }
    ids
}

fn blank_tool_call_ids(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                blank_tool_call_ids(item);
            }
        }
        Value::Object(map) => {
            if map.contains_key("toolCallId") {
                map.insert("toolCallId".to_owned(), Value::String(String::new()));
            }
            for child in map.values_mut() {
                blank_tool_call_ids(child);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[test]
fn result_birth_times_do_not_change_provider_request_bytes() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let mut request = turn(case);
        let Ok(expected) = request_body(&request) else {
            continue;
        };
        for message in &mut request.messages {
            *message = message
                .clone()
                .created_at(Some(trogonai_harness_types::UnixMillis::new(123)));
        }
        assert_eq!(request_body(&request).unwrap(), expected);
    }
}
