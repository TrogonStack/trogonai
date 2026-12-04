use trogonai_harness_contracts::schema::{DESCRIPTION_MAX_BYTES, capped_description};

use std::path::PathBuf;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::ToolName;
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: None,
    }
}

fn refusal(arguments: &Value) -> &'static str {
    decode(arguments).expect_err("these arguments are not a command")
}

#[test]
fn a_lifecycle_command_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "lifecycle": { "id": "child-1", "action": "cancel" } }
    }))
    .expect("a lifecycle command");
    let Command::Lifecycle(lifecycle) = command else {
        panic!("a lifecycle command decodes as one");
    };
    assert_eq!(lifecycle.id.as_str(), "child-1");
    assert_eq!(lifecycle.action, LifecycleAction::Cancel);
}

#[test]
fn the_shape_of_the_call_is_checked_before_what_it_asks_for() {
    assert_eq!(refusal(&json!([])), "invalid_root");
    assert_eq!(refusal(&json!({})), "missing_command");
    assert_eq!(refusal(&json!({ "command": {}, "extra": 1 })), "unknown_field");
    assert_eq!(refusal(&json!({ "command": { "nope": {} } })), "unknown_field");
    assert_eq!(refusal(&json!({ "command": 1 })), "invalid_field_type");
    assert_eq!(
        refusal(&json!({ "command": { "lifecycle": { "id": "child-1" } } })),
        "missing_field"
    );
    assert_eq!(
        refusal(&json!({ "command": { "lifecycle": { "id": "c", "action": "explode" } } })),
        "invalid_enum"
    );
    assert_eq!(
        refusal(&json!({ "command": { "inspect": { "id": "c", "limit": 0 } } })),
        "invalid_integer"
    );
}

#[test]
fn a_command_the_domain_refuses_is_reported_under_the_domains_code() {
    assert_eq!(refusal(&json!({ "command": {} })), "invalid_branch_selection");
    assert_eq!(
        refusal(&json!({ "command": { "create": { "name": "helper", "mode": "one_off" } } })),
        "missing_one_off_prompt"
    );
}

#[test]
fn an_inspection_is_the_only_command_that_only_reads() {
    let tool = SubagentTool::new();
    assert!(tool.call_reads_only(&json!({
        "command": { "inspect": { "id": "child-1", "sections": ["status"] } }
    })));
    assert!(!tool.call_reads_only(&json!({
        "command": { "lifecycle": { "id": "child-1", "action": "cancel" } }
    })));
    assert!(
        !tool.call_reads_only(&json!({ "command": {} })),
        "arguments that are not a command read nothing and change nothing"
    );
}

#[test]
fn a_subagent_tool_without_a_child_host_is_not_advertised() {
    assert!(!SubagentTool::new().is_available(&memory_host(MemoryFileSystem::new())));
}

#[test]
fn a_call_with_nothing_to_carry_it_out_says_so_in_the_answer_document() {
    let error = block_on(SubagentTool::new().call(
        json!({ "command": { "lifecycle": { "id": "child-1", "action": "cancel" } } }),
        &context(),
    ))
    .expect_err("nothing is managing children");
    let ToolError::Failed(body) = error else {
        panic!("a subagent call that could not be carried out reports a failure");
    };
    assert!(body.contains("\"ok\":false"), "{body}");
    assert!(body.contains("\"error_code\":\"host_unavailable\""), "{body}");
    assert!(body.contains("\"operation_id\":\"c1\""), "{body}");
}

#[test]
fn a_call_that_is_not_a_command_is_refused_before_anything_is_asked_to_carry_it_out() {
    let error =
        block_on(SubagentTool::new().call(json!({}), &context())).expect_err("these arguments are not a command");
    let ToolError::Failed(body) = error else {
        panic!("arguments that are not a command report a failure");
    };
    assert!(body.contains("\"error_code\":\"missing_command\""), "{body}");
}

struct StubProvider;

#[async_trait::async_trait(?Send)]
impl SubagentProvider for StubProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert!(matches!(command, Command::Inspect(_)));
        Outcome::refused(invocation_id.as_str(), "child_missing", false)
    }
}

#[test]
fn decode_inspect_command_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "inspect": {
                "id": "child-1",
                "sections": ["status", "messages"]
            }
        }
    }))
    .expect("an inspect command");
    assert!(matches!(command, Command::Inspect(_)));
}

#[test]
fn decode_message_command_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "message": {
                "send": {
                    "id": "child-1",
                    "content": "hello"
                }
            }
        }
    }))
    .expect("a message command");
    assert!(matches!(command, Command::Message(_)));
}

#[test]
fn decode_create_command_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "create": {
                "name": "helper",
                "mode": "one_off",
                "prompt": "review this"
            }
        }
    }))
    .expect("a create command");
    assert!(matches!(command, Command::Create(_)));
}

#[test]
fn a_managed_tool_is_advertised_when_a_provider_is_present() {
    let tool = SubagentTool::new().managed_by(Arc::new(StubProvider));
    assert!(tool.is_available(&memory_host(MemoryFileSystem::new())));
}

#[test]
fn a_managed_tool_forwards_inspect_commands_to_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(StubProvider));
    let error = block_on(tool.call(
        json!({
            "command": {
                "inspect": {
                    "id": "child-1",
                    "sections": ["status"]
                }
            }
        }),
        &context(),
    ))
    .expect_err("missing children are refused");
    let ToolError::Failed(body) = error else {
        panic!("refusals are returned as failed tool outcomes");
    };
    assert!(body.contains("child_missing"), "{body}");
}

#[test]
fn the_schema_says_exactly_one_branch_and_no_field_nobody_described() {
    let schema = SubagentTool::new().spec.input_schema.clone();
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["minProperties"], json!(1));
    assert_eq!(schema["maxProperties"], json!(1));
    let command = &schema["properties"]["command"];
    assert_eq!(command["minProperties"], json!(1));
    assert_eq!(command["maxProperties"], json!(1));
    assert_eq!(
        command["properties"]["create"]["properties"]["mode"]["enum"],
        json!(["one_off", "persistent"])
    );
    assert_eq!(
        command["properties"]["inspect"]["properties"]["sections"]["maxItems"],
        json!(6)
    );
}

#[test]
fn the_manager_api_is_shown_in_summary_and_the_simple_form_in_full() {
    let schema = SubagentTool::new().spec.input_schema.clone();
    let command = &schema["properties"]["command"]["properties"];

    assert_eq!(command["create"]["required"], json!(["name", "mode"]));
    assert!(command["create"]["properties"]["notifications"].is_null());
    assert!(
        command["create"]["description"]
            .as_str()
            .is_some_and(|said| said.contains("notifications")),
        "an optional field left out of the summary is still named"
    );
    assert!(command["inspect"]["properties"]["wait"].is_null());
    assert!(
        command["inspect"]["description"]
            .as_str()
            .is_some_and(|said| said.contains("wait"))
    );
    assert_eq!(command["configure"]["required"], json!(["id"]));
    assert_eq!(
        schema["properties"]["request"]["oneOf"][1]["required"],
        json!(["action", "agent", "message"])
    );
    // Resent with every request: grows only by a deliberate change here.
    // The last one was `request.run.access`, which says on the field what
    // a read-only child may not do.
    let bytes = serde_json::to_string(&schema).expect("a schema is JSON").len();
    assert!(bytes <= 4_800, "the subagent schema grew to {bytes} bytes");
}

#[test]
fn a_command_using_a_field_the_summary_leaves_out_is_still_a_command() {
    let command = decode(&json!({
        "command": {
            "create": {
                "name": "watcher",
                "mode": "persistent",
                "notifications": { "milestones": ["ready"] }
            }
        }
    }));

    assert!(command.is_ok(), "{command:?}");
}

#[test]
fn a_refused_command_carries_the_full_shape_of_the_branch_it_named() {
    let error =
        block_on(SubagentTool::new().call(json!({ "command": { "create": { "name": "watcher" } } }), &context()))
            .expect_err("create without a mode is not a command");
    let ToolError::Failed(body) = error else {
        panic!("a refused command reports a failure");
    };

    assert!(body.contains("\"error_code\":\"missing_mode\""), "{body}");
    assert!(body.contains("command.create takes this shape"), "{body}");
    assert!(
        body.contains("notifications"),
        "the shape names what the summary left out: {body}"
    );
}

/// The reason a refused call carries back to the model.
fn refusal_reason(arguments: Value) -> String {
    let error = block_on(SubagentTool::new().call(arguments, &context())).expect_err("these arguments are not a call");
    let ToolError::Failed(body) = error else {
        panic!("a refused call reports a failure");
    };
    let body: Value = serde_json::from_str(&body).expect("a refusal is JSON");
    body["requested"]
        .as_str()
        .unwrap_or_else(|| panic!("the refusal carries a reason: {body}"))
        .to_owned()
}

#[test]
fn a_request_flattened_beside_request_is_told_which_fields_go_inside_it() {
    // Every field beside a `request` that names something instead of holding it.
    let reason = refusal_reason(json!({
        "request": "run",
        "action": "run",
        "access": "read_only",
        "task": "run uname -a"
    }));

    assert!(reason.contains("belong inside request"), "{reason}");
    for field in ["`action`", "`access`", "`task`"] {
        assert!(reason.contains(field), "{field} is named: {reason}");
    }
    assert!(reason.contains("request.run takes this shape"), "{reason}");
}

#[test]
fn a_run_flattened_beside_an_empty_request_is_read_as_the_flat_form() {
    // The shape a model whose function calls cannot nest sent in a live run.
    for empty in [json!(""), Value::Null] {
        let call = decode_call(&json!({
            "request": empty,
            "action": "run",
            "isolation": "worktree",
            "access": "read_only",
            "task": "survey"
        }))
        .expect("a flattened run beside an empty request is still a run");
        let Call::Request(request) = call else {
            panic!("a run is a request");
        };
        assert_eq!(request.isolation(), ChildIsolation::Worktree);
        assert_eq!(request.access(), ChildAccess::ReadOnly);
    }
}

#[test]
fn a_flattened_run_still_refuses_a_field_no_run_has() {
    let reason = refusal_reason(json!({
        "request": "",
        "action": "run",
        "task": "survey",
        "cwd": "/tmp"
    }));

    assert!(reason.contains("`cwd`"), "{reason}");
}

#[test]
fn a_field_a_run_request_does_not_have_is_named() {
    let reason = refusal_reason(json!({
        "request": { "action": "run", "task": "survey", "cwd": "/tmp" }
    }));

    assert!(reason.contains("request.run has no field `cwd`"), "{reason}");
    assert!(reason.contains("\"task\""), "the shape lists the real fields: {reason}");
}

#[test]
fn a_request_naming_no_action_it_has_is_shown_both_actions() {
    let reason = refusal_reason(json!({ "request": { "action": "spawn", "task": "survey" } }));

    assert!(reason.contains("request.action is run or message"), "{reason}");
    assert!(reason.contains("\"agent\""), "the message form is shown too: {reason}");
}

#[test]
fn a_field_a_command_branch_does_not_have_is_named() {
    let reason = refusal_reason(json!({
        "command": { "create": { "name": "scout", "mode": "persistent", "cwd": "/tmp" } }
    }));

    assert!(reason.contains("command.create has no field `cwd`"), "{reason}");
}

#[test]
fn a_field_beside_command_is_told_to_go_inside_it() {
    let reason = refusal_reason(json!({
        "command": { "create": { "name": "scout", "mode": "persistent" } },
        "access": "read_only"
    }));

    assert!(reason.contains("`access` belong inside command"), "{reason}");
}

#[test]
fn the_description_reaches_a_provider_whole() {
    let description = SubagentTool::new().spec.description;

    assert!(
        description.len() <= DESCRIPTION_MAX_BYTES,
        "{} bytes is more than a provider is sent",
        description.len()
    );
    assert_eq!(capped_description(&description), description);
}

#[test]
fn the_description_says_both_ways_to_call_it_and_how_to_wait() {
    let description = SubagentTool::new().spec.description;

    for said in [
        "When to use:",
        "When NOT to use:",
        "request is the simple form",
        "action run",
        "action message",
        "command is the full manager API",
        "inspect.wait",
    ] {
        assert!(description.contains(said), "missing {said:?}: {description}");
    }
}

#[test]
fn what_a_field_means_is_said_on_the_field() {
    let schema = SubagentTool::new().spec.input_schema.clone();
    let command = &schema["properties"]["command"]["properties"];

    let sections = command["inspect"]["properties"]["sections"]["description"]
        .as_str()
        .expect("the sections field is described");
    for section in ["status", "messages", "tool_activity"] {
        assert!(sections.contains(section), "missing {section}: {sections}");
    }

    let message = &command["message"]["properties"];
    assert!(
        message["send"]["description"]
            .as_str()
            .expect("send is described")
            .contains("Chat content always goes here")
    );
    assert!(
        message["milestone"]["description"]
            .as_str()
            .expect("milestone is described")
            .contains("Never chat content")
    );
}

#[test]
fn no_field_description_is_longer_than_a_provider_is_sent() {
    fn too_long(value: &serde_json::Value, path: &str, found: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(fields) => {
                for (key, child) in fields {
                    let here = format!("{path}/{key}");
                    match child.as_str() {
                        Some(text) if key == "description" => {
                            if text.len() > DESCRIPTION_MAX_BYTES {
                                found.push(here);
                            }
                        }
                        _ => too_long(child, &here, found),
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    too_long(child, &format!("{path}/{index}"), found);
                }
            }
            _ => {}
        }
    }

    let mut found = Vec::new();
    too_long(&SubagentTool::new().spec.input_schema, "", &mut found);
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn decode_configure_command_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "configure": {
                "id": "child-1",
                "model": "openai/gpt-5",
                "effort": "high"
            }
        }
    }))
    .expect("a configure command");
    assert!(matches!(command, Command::Configure(_)));
}

#[test]
fn decode_lifecycle_resume_action_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "lifecycle": { "id": "child-1", "action": "resume" } }
    }))
    .expect("a lifecycle command");
    let Command::Lifecycle(lifecycle) = command else {
        panic!("a lifecycle command decodes as one");
    };
    assert_eq!(lifecycle.action, LifecycleAction::Resume);
}

#[test]
fn decode_relationship_attach_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "relationship": {
                "action": "attach",
                "id": "child-1",
                "parent_id": "parent-1"
            }
        }
    }))
    .expect("a relationship command");
    assert!(matches!(command, Command::Relationship(_)));
}

#[test]
fn message_send_missing_content_is_refused_before_execution() {
    assert_eq!(
        refusal(&json!({ "command": { "message": { "send": { "id": "child-1" } } } })),
        "missing_field"
    );
}

#[test]
fn inspect_without_sections_is_refused_at_validation() {
    assert_eq!(
        refusal(&json!({ "command": { "inspect": { "id": "child-1" } } })),
        "invalid_inspect_sections"
    );
}

struct CreateStubProvider;

#[async_trait::async_trait(?Send)]
impl SubagentProvider for CreateStubProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert!(matches!(command, Command::Create(_)));
        Outcome::refused(invocation_id.as_str(), "host_failure", true)
    }
}

#[test]
fn a_managed_tool_forwards_create_commands_to_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(CreateStubProvider));
    let error = block_on(tool.call(
        json!({
            "command": {
                "create": {
                    "name": "helper",
                    "mode": "one_off",
                    "prompt": "review this"
                }
            }
        }),
        &context(),
    ))
    .expect_err("create refusals are returned as failed tool outcomes");
    let ToolError::Failed(body) = error else {
        panic!("refusals are returned as failed tool outcomes");
    };
    assert!(body.contains("host_failure"), "{body}");
}

#[test]
fn lifecycle_close_action_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "lifecycle": { "id": "child-1", "action": "close" } }
    }))
    .expect("a lifecycle command");
    let Command::Lifecycle(lifecycle) = command else {
        panic!("a lifecycle command decodes as one");
    };
    assert_eq!(lifecycle.action, LifecycleAction::Close);
}

#[test]
fn decode_lifecycle_reopen_action_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "lifecycle": { "id": "child-1", "action": "reopen" } }
    }))
    .expect("a lifecycle command");
    let Command::Lifecycle(lifecycle) = command else {
        panic!("a lifecycle command decodes as one");
    };
    assert_eq!(lifecycle.action, LifecycleAction::Reopen);
}

#[test]
fn decode_relationship_detach_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "relationship": { "action": "detach", "id": "child-1" } }
    }))
    .expect("a relationship command");
    assert!(matches!(command, Command::Relationship(_)));
}

#[test]
fn decode_relationship_reparent_requires_a_parent_id() {
    assert_eq!(
        refusal(&json!({
            "command": { "relationship": { "action": "reparent", "id": "child-1" } }
        })),
        "invalid_relationship"
    );
}

#[test]
fn configure_missing_id_is_refused_before_execution() {
    assert_eq!(
        refusal(&json!({ "command": { "configure": { "model": "openai/gpt-5" } } })),
        "missing_field"
    );
}

#[test]
fn decode_create_persistent_mode_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "create": {
                "name": "helper",
                "mode": "persistent",
                "prompt": "stay ready"
            }
        }
    }))
    .expect("a create command");
    assert!(matches!(command, Command::Create(_)));
}

#[test]
fn decode_message_milestone_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "message": { "milestone": { "name": "auth reviewed" } } }
    }))
    .expect("a milestone command");
    assert!(matches!(command, Command::Message(_)));
}

#[test]
fn decode_inspect_messages_section_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "inspect": {
                "id": "child-1",
                "sections": ["status", "messages"]
            }
        }
    }))
    .expect("an inspect command");
    assert!(matches!(command, Command::Inspect(_)));
}

struct MessageStubProvider;

#[async_trait::async_trait(?Send)]
impl SubagentProvider for MessageStubProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert!(matches!(command, Command::Message(_)));
        Outcome::refused(invocation_id.as_str(), "child_missing", false)
    }
}

#[test]
fn a_managed_tool_forwards_message_commands_to_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(MessageStubProvider));
    let error = block_on(tool.call(
        json!({
            "command": {
                "message": {
                    "send": { "id": "child-1", "content": "hello" }
                }
            }
        }),
        &context(),
    ))
    .expect_err("message refusals are returned as failed tool outcomes");
    let ToolError::Failed(body) = error else {
        panic!("refusals are returned as failed tool outcomes");
    };
    assert!(body.contains("child_missing"), "{body}");
}

struct LifecycleStubProvider;

#[async_trait::async_trait(?Send)]
impl SubagentProvider for LifecycleStubProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert!(matches!(command, Command::Lifecycle(_)));
        Outcome::refused(invocation_id.as_str(), "child_missing", false)
    }
}

#[test]
fn a_managed_tool_forwards_lifecycle_commands_to_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(LifecycleStubProvider));
    let error = block_on(tool.call(
        json!({
            "command": { "lifecycle": { "id": "child-1", "action": "cancel" } }
        }),
        &context(),
    ))
    .expect_err("lifecycle refusals are returned as failed tool outcomes");
    let ToolError::Failed(body) = error else {
        panic!("refusals are returned as failed tool outcomes");
    };
    assert!(body.contains("child_missing"), "{body}");
}

#[test]
fn message_send_and_milestone_together_is_refused() {
    assert_eq!(
        refusal(&json!({
            "command": {
                "message": {
                    "send": { "id": "child-1", "content": "hello" },
                    "milestone": { "name": "done" }
                }
            }
        })),
        "invalid_nested_branch_selection"
    );
}

#[test]
fn configure_with_no_mutations_is_refused() {
    assert_eq!(
        refusal(&json!({ "command": { "configure": { "id": "child-1" } } })),
        "empty_configuration"
    );
}

#[test]
fn create_with_an_invalid_mode_is_refused() {
    assert_eq!(
        refusal(&json!({
            "command": {
                "create": {
                    "name": "helper",
                    "mode": "forever",
                    "prompt": "stay ready"
                }
            }
        })),
        "invalid_enum"
    );
}

#[test]
fn inspect_with_an_unknown_section_is_refused() {
    assert_eq!(
        refusal(&json!({
            "command": {
                "inspect": {
                    "id": "child-1",
                    "sections": ["status", "nope"]
                }
            }
        })),
        "invalid_enum"
    );
}

#[test]
fn inspect_wait_until_must_be_settled_when_present() {
    assert_eq!(
        refusal(&json!({
            "command": {
                "inspect": {
                    "id": "child-1",
                    "sections": ["status"],
                    "wait": { "until": "done" }
                }
            }
        })),
        "invalid_enum"
    );
}

#[test]
fn decode_relationship_attach_without_parent_survives_the_two_passes() {
    let command = decode(&json!({
        "command": { "relationship": { "action": "attach", "id": "child-1" } }
    }))
    .expect("a relationship command");
    assert!(matches!(command, Command::Relationship(_)));
}

#[test]
fn relationship_detach_rejects_a_parent_id() {
    assert_eq!(
        refusal(&json!({
            "command": {
                "relationship": {
                    "action": "detach",
                    "id": "child-1",
                    "parent_id": "parent-1"
                }
            }
        })),
        "invalid_relationship"
    );
}

#[test]
fn decode_relationship_reparent_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "relationship": {
                "action": "reparent",
                "id": "child-1",
                "parent_id": "parent-1"
            }
        }
    }))
    .expect("a relationship command");
    assert!(matches!(command, Command::Relationship(_)));
}

#[test]
fn decode_inspect_tool_activity_section_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "inspect": {
                "id": "child-1",
                "sections": ["tool_activity"]
            }
        }
    }))
    .expect("an inspect command");
    assert!(matches!(command, Command::Inspect(_)));
}

#[test]
fn milestone_missing_name_is_refused() {
    assert_eq!(
        refusal(&json!({ "command": { "message": { "milestone": {} } } })),
        "missing_field"
    );
}

#[test]
fn create_and_inspect_together_is_refused() {
    assert_eq!(
        refusal(&json!({
            "command": {
                "create": {
                    "name": "helper",
                    "mode": "one_off",
                    "prompt": "review"
                },
                "inspect": {
                    "id": "child-1",
                    "sections": ["status"]
                }
            }
        })),
        "invalid_branch_selection"
    );
}

struct ConfigureStubProvider;

#[async_trait::async_trait(?Send)]
impl SubagentProvider for ConfigureStubProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert!(matches!(command, Command::Configure(_)));
        Outcome::refused(invocation_id.as_str(), "child_missing", false)
    }
}

#[test]
fn a_managed_tool_forwards_configure_commands_to_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(ConfigureStubProvider));
    let error = block_on(tool.call(
        json!({
            "command": {
                "configure": {
                    "id": "child-1",
                    "model": "openai/gpt-5"
                }
            }
        }),
        &context(),
    ))
    .expect_err("configure refusals are returned as failed tool outcomes");
    let ToolError::Failed(body) = error else {
        panic!("refusals are returned as failed tool outcomes");
    };
    assert!(body.contains("child_missing"), "{body}");
}

struct RelationshipStubProvider;

#[async_trait::async_trait(?Send)]
impl SubagentProvider for RelationshipStubProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert!(matches!(command, Command::Relationship(_)));
        Outcome::refused(invocation_id.as_str(), "child_missing", false)
    }
}

#[test]
fn a_managed_tool_forwards_relationship_commands_to_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(RelationshipStubProvider));
    let error = block_on(tool.call(
        json!({
            "command": {
                "relationship": { "action": "detach", "id": "child-1" }
            }
        }),
        &context(),
    ))
    .expect_err("relationship refusals are returned as failed tool outcomes");
    let ToolError::Failed(body) = error else {
        panic!("refusals are returned as failed tool outcomes");
    };
    assert!(body.contains("child_missing"), "{body}");
}

#[test]
fn message_milestone_does_not_count_as_reads_only() {
    let tool = SubagentTool::new();
    assert!(!tool.call_reads_only(&json!({
        "command": { "message": { "milestone": { "name": "done" } } }
    })));
}

#[test]
fn configure_does_not_count_as_reads_only() {
    let tool = SubagentTool::new();
    assert!(!tool.call_reads_only(&json!({
        "command": {
            "configure": { "id": "child-1", "model": "openai/gpt-5" }
        }
    })));
}

#[test]
fn lifecycle_reopen_does_not_count_as_reads_only() {
    let tool = SubagentTool::new();
    assert!(!tool.call_reads_only(&json!({
        "command": { "lifecycle": { "id": "child-1", "action": "reopen" } }
    })));
}

#[test]
fn inspect_with_wait_settled_survives_the_two_passes() {
    let command = decode(&json!({
        "command": {
            "inspect": {
                "id": "child-1",
                "sections": ["status"],
                "wait": { "until": "settled", "timeout_ms": 1000 }
            }
        }
    }))
    .expect("an inspect command");
    assert!(matches!(command, Command::Inspect(_)));
}

fn request_refusal(arguments: &Value) -> &'static str {
    decode_request(arguments).expect_err("these arguments are not a request")
}

#[test]
fn decode_accepts_only_delegation_intents() {
    for (arguments, action) in [
        (json!({"request": {"action": "run", "task": "do it"}}), "run"),
        (
            json!({"request": {"action": "message", "agent": "reviewer", "message": "next"}}),
            "message",
        ),
        (
            json!({"request": {"action": "message", "agent": "reviewer", "instructions": "Review strictly.", "message": "next"}}),
            "message",
        ),
        (
            json!({"request": {"action": "run", "task": "do it", "model": "gpt-5.6-sol-fast", "effort": "medium"}}),
            "run",
        ),
        (
            json!({"request": {"action": "message", "agent": "reviewer", "message": "next", "model": "gpt-5.6-sol-fast"}}),
            "message",
        ),
        (
            json!({"request": {"action": "message", "agent": "reviewer", "message": "next", "effort": "high"}}),
            "message",
        ),
    ] {
        let request = decode_request(&arguments).expect("a delegation intent");
        assert_eq!(format!("{:?}", request.action()).to_lowercase(), action, "{arguments}");
    }
    for action in ["wait", "stop", "cancel", "inspect"] {
        assert_eq!(
            request_refusal(&json!({"request": {"action": action, "child_id": "01J00000000000000000000000"}})),
            "invalid_enum"
        );
    }
    assert_eq!(request_refusal(&json!({"request": {"action": "wait"}})), "invalid_enum");
}

#[test]
fn decode_rejects_invalid_creation_overrides() {
    for (arguments, code) in [
        (
            json!({"request": {"action": "run", "task": "do it", "model": ""}}),
            "invalid_model",
        ),
        (
            json!({"request": {"action": "run", "task": "do it", "effort": "not an effort!"}}),
            "invalid_effort",
        ),
        (
            json!({"request": {"action": "message", "agent": "reviewer", "message": "next", "model": 7}}),
            "invalid_field_type",
        ),
        (
            json!({"request": {"action": "run", "task": "do it", "provider": "gateway"}}),
            "unknown_field",
        ),
    ] {
        assert_eq!(request_refusal(&arguments), code, "{arguments}");
    }
}

#[test]
fn decode_rejects_cross_action_fields_and_a_request_that_is_not_an_object() {
    assert_eq!(
        request_refusal(&json!({"request": {"action": "wait", "child_id": "x", "task": "wrong"}})),
        "invalid_enum"
    );
    assert_eq!(
        request_refusal(&json!({"request": {"action": "run", "task": "x", "agent": "a"}})),
        "unknown_field"
    );
    assert_eq!(request_refusal(&json!({"request": null})), "invalid_field_type");
    assert_eq!(request_refusal(&json!({"request": {}})), "missing_field");
    assert_eq!(request_refusal(&json!({"request": {"action": "run"}})), "missing_field");
    assert_eq!(
        request_refusal(&json!({"request": {"action": "message", "agent": "Bad Name", "message": "x"}})),
        "invalid_agent"
    );
    assert_eq!(
        request_refusal(&json!({"request": {"action": "run", "task": ""}})),
        "invalid_task"
    );
    assert_eq!(
        request_refusal(&json!({"request": {"action": "message", "agent": "a", "message": ""}})),
        "invalid_message"
    );
    assert_eq!(
        request_refusal(&json!({"request": {"action": "message", "agent": "a", "message": "x", "instructions": ""}})),
        "invalid_instructions"
    );
}

#[test]
fn both_forms_decode_through_one_entry_point() {
    assert!(matches!(
        decode_call(&json!({"command": {"inspect": {"id": "child-1", "sections": ["status"]}}})),
        Ok(Call::Command(Command::Inspect(_)))
    ));
    assert!(matches!(
        decode_call(&json!({"request": {"action": "run", "task": "do it"}})),
        Ok(Call::Request(_))
    ));
    assert_eq!(decode_call(&json!({"request": null})), Err("invalid_field_type"));
}

struct RequestProvider;

#[async_trait(?Send)]
impl SubagentProvider for RequestProvider {
    async fn execute(
        &self,
        _command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        Outcome::refused(invocation_id.as_str(), "wrong_path", false)
    }

    async fn execute_request(
        &self,
        request: &ModelRequest,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        assert_eq!(
            request.action(),
            trogonai_harness_subagent::model_contract::Action::Message
        );
        Outcome::refused(invocation_id.as_str(), "child_busy", false)
    }
}

#[test]
fn a_request_call_reaches_the_managed_path_of_the_provider() {
    let tool = SubagentTool::new().managed_by(Arc::new(RequestProvider));
    let error = block_on(tool.call(
        json!({"request": {"action": "message", "agent": "reviewer", "message": "next"}}),
        &context(),
    ))
    .expect_err("the stub refuses");
    let ToolError::Failed(body) = error else {
        panic!("a refusal is a failed call");
    };
    assert!(body.contains("child_busy"), "{body}");
}

/// Answers every request as a root that already holds as many children as it may.
struct FullRootProvider;

#[async_trait(?Send)]
impl SubagentProvider for FullRootProvider {
    async fn execute(
        &self,
        _command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        Outcome::refused(invocation_id.as_str(), "wrong_path", false)
    }

    async fn execute_request(
        &self,
        _request: &ModelRequest,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        Outcome::limit_refused(invocation_id.as_str(), ChildLimit::ChildCount)
    }
}

#[test]
fn child_limit_reached_is_not_retryable_and_carries_what_to_do_instead() {
    let tool = SubagentTool::new().managed_by(Arc::new(FullRootProvider));
    let error = block_on(tool.call(json!({"request": {"action": "run", "task": "do it"}}), &context()))
        .expect_err("a full root refuses");
    let ToolError::Failed(body) = error else {
        panic!("a refusal is a failed call");
    };
    let document: Value = serde_json::from_str(&body).expect("the refusal is json");
    assert_eq!(document["error_code"], "child_limit_reached");
    assert_eq!(document["retryable"], false);
    assert_eq!(document["requested"], ChildLimit::ChildCount.guidance());
    assert_eq!(
        tool.failure_detail(&body).as_deref(),
        Some(ChildLimit::ChildCount.guidance())
    );
}

#[test]
fn every_child_limit_code_has_a_failure_detail() {
    for limit in ChildLimit::ALL {
        let body = Outcome::refused("call-1", limit.code(), false).render();
        assert_eq!(
            failure_detail(&body).as_deref(),
            Some(limit.guidance()),
            "{}",
            limit.code()
        );
    }
}

#[test]
fn a_request_call_without_a_provider_reports_host_unavailable() {
    let error = block_on(SubagentTool::new().call(json!({"request": {"action": "run", "task": "do it"}}), &context()))
        .expect_err("nothing manages children");
    let ToolError::Failed(body) = error else {
        panic!("a refusal is a failed call");
    };
    assert!(body.contains("host_unavailable"), "{body}");
}

#[test]
fn the_schema_offers_both_forms_with_the_contract_request_shape() {
    let schema = SubagentTool::new().spec.input_schema.clone();
    let request = &schema["properties"]["request"];
    let branches = request["oneOf"].as_array().expect("run and message");
    assert_eq!(branches.len(), 2);
    assert_eq!(branches[0]["properties"]["action"]["enum"], json!(["run"]));
    assert_eq!(branches[0]["required"], json!(["action", "task"]));
    assert_eq!(branches[1]["properties"]["action"]["enum"], json!(["message"]));
    assert_eq!(branches[1]["required"], json!(["action", "agent", "message"]));
    assert_eq!(branches[1]["additionalProperties"], json!(false));
    assert!(schema["properties"]["command"]["properties"]["create"].is_object());
}

/// Remembers the span each managed request was asked under.
#[derive(Default)]
struct TracedProvider(std::sync::Mutex<Vec<Option<trogonai_harness_telemetry::SpanContext>>>);

#[async_trait(?Send)]
impl SubagentProvider for TracedProvider {
    async fn execute(
        &self,
        _command: &Command,
        invocation_id: &ToolCallId,
        _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        Outcome::refused(invocation_id.as_str(), "wrong_path", false)
    }

    async fn execute_request(
        &self,
        _request: &ModelRequest,
        invocation_id: &ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        self.0.lock().expect("not poisoned").push(trace_parent);
        Outcome::refused(invocation_id.as_str(), "child_busy", false)
    }
}

#[test]
fn a_subagent_call_hands_its_span_to_the_provider_for_the_child() {
    let provider = Arc::new(TracedProvider::default());
    let tool = SubagentTool::new().managed_by(provider.clone());
    let span = trogonai_harness_telemetry::SpanContext::from_traceparent(
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
    )
    .ok();
    let request = json!({"request": {"action": "message", "agent": "reviewer", "message": "next"}});

    let _ = block_on(tool.call(request.clone(), &context().with_trace_parent(span)));
    let _ = block_on(tool.call(request, &context()));

    assert_eq!(*provider.0.lock().expect("not poisoned"), [span, None]);
}

#[test]
fn a_run_and_a_create_may_each_ask_for_a_read_only_child() {
    let request = decode_request(&json!({"request": {"action": "run", "task": "survey", "access": "read_only"}}))
        .expect("a read-only run");
    assert_eq!(request.access(), ChildAccess::ReadOnly);
    let omitted =
        decode_request(&json!({"request": {"action": "run", "task": "survey"}})).expect("a run naming no access");
    assert_eq!(omitted.access(), ChildAccess::Full);

    let Command::Create(create) = decode(&json!({
        "command": {"create": {"name": "scout", "mode": "persistent", "access": "read_only"}}
    }))
    .expect("a read-only create") else {
        panic!("a create decodes as one");
    };
    assert_eq!(create.configuration.access, ChildAccess::ReadOnly);
    let Command::Create(create) = decode(&json!({
        "command": {"create": {"name": "scout", "mode": "persistent"}}
    }))
    .expect("a create naming no access") else {
        panic!("a create decodes as one");
    };
    assert_eq!(create.configuration.access, ChildAccess::Full);
}

#[test]
fn an_access_nobody_described_is_refused_as_not_one_of_its_values() {
    assert_eq!(
        request_refusal(&json!({"request": {"action": "run", "task": "survey", "access": "write"}})),
        "invalid_enum"
    );
    assert_eq!(
        request_refusal(&json!({"request": {"action": "run", "task": "survey", "access": true}})),
        "invalid_field_type"
    );
    assert_eq!(
        refusal(&json!({"command": {"create": {"name": "scout", "mode": "persistent", "access": "admin"}}})),
        "invalid_enum"
    );
    assert_eq!(
        request_refusal(
            &json!({"request": {"action": "message", "agent": "scout", "message": "hi", "access": "read_only"}})
        ),
        "unknown_field",
        "a message request cannot choose an access, so it cannot change one either"
    );
    assert_eq!(
        refusal(&json!({"command": {"configure": {"id": "child-1", "access": "full"}}})),
        "unknown_field",
        "configure cannot widen a read-only child, because it cannot name an access at all"
    );
}

#[test]
fn an_invalid_access_reaches_the_model_as_a_result_it_can_correct() {
    struct NeverAsked;

    #[async_trait::async_trait(?Send)]
    impl SubagentProvider for NeverAsked {
        async fn execute(
            &self,
            _command: &Command,
            _invocation_id: &ToolCallId,
            _trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
        ) -> Outcome {
            panic!("a call that does not decode never reaches the provider")
        }
    }

    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the registry holds tools as Arc and this test never leaves its thread"
    )]
    let tool = Arc::new(SubagentTool::new().managed_by(Arc::new(NeverAsked)));
    let mut registry = trogonai_harness_tooling::Registry::new();
    registry.register(tool).expect("one tool");
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(registry, Arc::new(trogonai_harness_contracts::AllowAll));
    let call = trogonai_harness_types::ToolCall::local(
        ToolCallId::new("c1").expect("a call id"),
        ToolName::new("subagent").expect("a tool name"),
        json!({"request": {"action": "run", "task": "survey", "access": "write"}}).to_string(),
    );

    let result = block_on(dispatcher.dispatch(&call, &context()));

    assert_eq!(result.status, trogonai_harness_types::ToolStatus::Error);
    assert!(
        result.content.contains("\"error_code\":\"invalid_enum\""),
        "{}",
        result.content
    );
}

#[test]
fn the_model_is_told_what_access_means_where_it_can_choose_one() {
    let schema = SubagentTool::new().spec().input_schema.to_string();
    assert!(schema.contains("read_only"), "{schema}");
    let create = create_schema(false).to_json().to_string();
    assert!(create.contains("\"access\""), "{create}");
    assert!(!configure_schema().to_json().to_string().contains("\"access\""));
}
