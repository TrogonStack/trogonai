use std::sync::Arc;

use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn call(name: &str) -> ToolCall {
    call_with(name, "{}")
}

fn call_with(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("r-call").expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        arguments_json.to_owned(),
    )
}

#[test]
fn a_call_is_titled_with_what_it_acts_on() {
    let registry = Registry::new()
        .with(Arc::new(crate::fixture::LabelledReadFile))
        .expect("one tool registers");

    assert_eq!(
        describe_tool_title(&registry, &call_with("read_file", r#"{"path":"notes/todo.txt"}"#)),
        "Reading notes/todo.txt"
    );
}

#[test]
fn a_call_that_names_nothing_is_titled_with_the_action_alone() {
    let registry = Registry::new()
        .with(Arc::new(crate::fixture::LabelledReadFile))
        .expect("one tool registers");

    assert_eq!(describe_tool_title(&registry, &call("read_file")), "Reading");
}

#[test]
fn a_name_no_tool_answers_to_is_shown_as_the_model_wrote_it() {
    let registry = Registry::new();

    assert_eq!(
        describe_tool_title(&registry, &call("mcp_weather_forecast")),
        "mcp_weather_forecast"
    );
}

#[test]
fn a_file_info_call_is_titled_with_the_path_it_checks() {
    let registry = Registry::new()
        .with(Arc::new(trogonai_harness_tools::FileInfoTool::new()))
        .expect("one tool registers");

    assert_eq!(
        describe_tool_title(&registry, &call_with("file_info", r#"{"path":"notes.txt"}"#)),
        "Checking notes.txt"
    );
}
