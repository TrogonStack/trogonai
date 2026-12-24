use trogonai_harness_types::ToolName;

use super::*;

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        arguments.to_string(),
    )
}

fn shell(id: &str, command: &str) -> ToolCall {
    call(id, "shell", serde_json::json!({"action": "run", "command": command}))
}

fn saved(handle: &str) -> String {
    format!("{{\"full_output_handle\":\"{handle}\"}}")
}

fn target(sources: &SavedOutputSources, call: &ToolCall) -> Option<String> {
    sources.resolve(call).map(|target| target.as_str().to_owned())
}

fn read(handle: &str) -> ToolCall {
    call(
        "read",
        READ_TOOL,
        serde_json::json!({"handle": handle, "start_byte": 9}),
    )
}

#[test]
fn a_read_names_the_command_that_saved_its_output() {
    let registry = Registry::new();
    let source = shell("c1", "seq 1 6000");
    let mut sources = SavedOutputSources::new();
    sources.record(&registry, "", &source, &saved("trogonai-managed-replay-1-ab.bin"), None);

    assert_eq!(
        target(&sources, &read("trogonai-managed-replay-1-ab.bin")).as_deref(),
        Some("more output from seq 1 6000")
    );
}

#[test]
fn the_newest_result_to_save_a_handle_wins() {
    let registry = Registry::new();
    let mut sources = SavedOutputSources::new();
    let older = shell("c1", "make old");
    let newer = shell("c2", "make new");
    sources.record(&registry, "", &older, &saved("h.bin"), None);
    sources.record(&registry, "", &newer, &saved("h.bin"), None);

    assert_eq!(
        target(&sources, &read("h.bin")).as_deref(),
        Some("more output from make new")
    );
}

#[test]
fn a_source_that_left_the_conversation_keeps_the_generic_label() {
    let sources = SavedOutputSources::new();

    assert_eq!(target(&sources, &read("h.bin")), None);
    assert_eq!(
        target(
            &sources,
            &call("q", READ_TOOL, serde_json::json!({"handle": "h.bin", "query": "boom"}))
        )
        .as_deref(),
        Some("saved output for \"boom\"")
    );
}

#[test]
fn a_call_that_is_not_a_read_is_never_named() {
    let mut sources = SavedOutputSources::new();
    sources.record(&Registry::new(), "", &shell("c1", "ls"), &saved("h.bin"), None);

    assert_eq!(target(&sources, &shell("c2", "ls")), None);
}
