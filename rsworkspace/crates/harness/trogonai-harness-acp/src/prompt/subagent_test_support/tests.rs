use std::sync::Arc;

use super::*;
use trogonai_harness_subagent::command::InspectSection;
use trogonai_harness_types::SessionId;

#[test]
fn prompt_handles_with_subagent_store_aligns_root_session_id() {
    let handles = prompt_handles_with_subagent_store();
    assert_eq!(handles.session.session_id.as_str(), ROOT);
    assert!(handles.connection.borrow().subagent_store.is_some());
}

#[test]
fn test_subagent_session_store_opens_a_writable_root() {
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new());
    let timer: Arc<dyn Timer> = Arc::new(FixedTimer::on(FixedClock::new()));
    let store = test_subagent_session_store(&clock, &timer);
    assert!(store.root().require_writable().is_ok());
}

#[test]
fn bound_provider_state_installs_a_turn_bound_host() {
    let (_turn, host, _provider) = bound_provider_state();
    assert!(host.is_some());
}

#[test]
fn inspect_tool_call_arguments_use_the_command_schema() {
    let call = inspect_tool_call("00000000-0000-4000-8000-000000000002", "call-7");
    assert!(call.arguments_json.contains("\"inspect\""));
    assert!(call.arguments_json.contains("00000000-0000-4000-8000-000000000002"));
}

#[test]
fn prompt_handles_with_subagent_tool_registers_the_shipped_name() {
    let handles = prompt_handles_with_subagent_tool();
    assert!(
        handles
            .cfg
            .active_tools()
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
}

#[test]
fn bound_shared_turn_state_shares_one_provider_arc_with_the_handles() {
    let (turn, _shared, host, provider) = bound_shared_turn_state();
    assert!(host.is_some());
    let handles_provider = Arc::clone(&turn.borrow().handles().subagent_provider);
    assert!(Arc::ptr_eq(&provider, &handles_provider));
}

#[test]
fn create_tool_call_arguments_use_the_command_schema() {
    let call = create_tool_call("review auth", "call-8");
    assert!(call.arguments_json.contains("\"create\""));
    assert!(call.arguments_json.contains("review auth"));
}

#[test]
fn lifecycle_tool_arguments_use_the_command_schema() {
    let json = lifecycle_tool_arguments(CHILD);
    assert!(json.contains("\"lifecycle\""));
    assert!(json.contains("\"cancel\""));
    assert!(json.contains(CHILD));
}

#[test]
fn fixture_constants_use_distinct_session_ids() {
    assert_ne!(ROOT, CHILD);
    assert_ne!(CHILD, MISSING_CHILD);
    assert_ne!(ROOT, MISSING_CHILD);
}

#[test]
fn inspect_command_targets_one_child_with_status_section() {
    let command = inspect_command(CHILD);
    let trogonai_harness_subagent::command::Command::Inspect(inspect) = command else {
        panic!("inspect_command builds an inspect branch");
    };
    assert_eq!(inspect.id, SessionId::new(CHILD).expect("a session id"));
    assert_eq!(inspect.sections, vec![InspectSection::Status]);
}

#[test]
fn subagent_call_uses_the_legacy_run_action_shape() {
    let call = subagent_call();
    assert!(call.arguments_json.contains("\"action\":\"run\""));
    assert!(call.arguments_json.contains("review the diff"));
}

#[test]
fn lifecycle_tool_call_wraps_cancel_for_one_child() {
    let call = lifecycle_tool_call(CHILD, "call-9");
    assert!(call.arguments_json.contains("\"lifecycle\""));
    assert!(call.arguments_json.contains(CHILD));
}

#[test]
fn message_tool_call_arguments_use_the_command_schema() {
    let call = message_tool_call(CHILD, "hello there", "call-10");
    assert!(call.arguments_json.contains("\"message\""));
    assert!(call.arguments_json.contains("hello there"));
}

#[test]
fn configure_tool_call_arguments_use_the_command_schema() {
    let call = configure_tool_call(CHILD, "call-11");
    assert!(call.arguments_json.contains("\"configure\""));
    assert!(call.arguments_json.contains(CHILD));
}

#[test]
fn lifecycle_resume_tool_call_arguments_use_the_command_schema() {
    let call = lifecycle_resume_tool_call(MISSING_CHILD, "call-12");
    assert!(call.arguments_json.contains("\"resume\""));
    assert!(call.arguments_json.contains(MISSING_CHILD));
}

#[test]
fn message_send_command_targets_one_child_with_content() {
    let command = message_send_command(CHILD, "check auth");
    let trogonai_harness_subagent::command::Command::Message(message) = command else {
        panic!("message_send_command builds a message branch");
    };
    let trogonai_harness_subagent::command::MessageCommand::Send { id, content } = message else {
        panic!("message_send_command builds a send branch");
    };
    assert_eq!(id, SessionId::new(CHILD).expect("a session id"));
    assert_eq!(content, "check auth");
}

#[test]
fn lifecycle_close_tool_call_arguments_use_the_command_schema() {
    let call = lifecycle_close_tool_call(MISSING_CHILD, "call-13");
    assert!(call.arguments_json.contains("\"close\""));
}

#[test]
fn relationship_detach_tool_call_arguments_use_the_command_schema() {
    let call = relationship_detach_tool_call(CHILD, "call-14");
    assert!(call.arguments_json.contains("\"detach\""));
    assert!(call.arguments_json.contains(CHILD));
}

#[test]
fn milestone_tool_call_arguments_use_the_command_schema() {
    let call = milestone_tool_call("auth reviewed", "call-15");
    assert!(call.arguments_json.contains("\"milestone\""));
    assert!(call.arguments_json.contains("auth reviewed"));
}

#[test]
fn persistent_create_tool_call_arguments_use_the_command_schema() {
    let call = persistent_create_tool_call("stay ready", "call-16");
    assert!(call.arguments_json.contains("\"persistent\""));
    assert!(call.arguments_json.contains("stay ready"));
}

#[test]
fn inspect_tool_call_with_sections_lists_each_requested_section() {
    let call = inspect_tool_call_with_sections(CHILD, &["status", "messages"], "call-17");
    assert!(call.arguments_json.contains("\"messages\""));
    assert!(call.arguments_json.contains("\"status\""));
}

#[test]
fn lifecycle_reopen_command_targets_one_child() {
    let command = lifecycle_reopen_command(CHILD);
    let trogonai_harness_subagent::command::Command::Lifecycle(lifecycle) = command else {
        panic!("lifecycle_reopen_command builds a lifecycle branch");
    };
    assert_eq!(lifecycle.id, SessionId::new(CHILD).expect("a session id"));
    assert_eq!(lifecycle.action, LifecycleAction::Reopen);
}

#[test]
fn milestone_command_carries_the_named_point() {
    let command = milestone_command("auth reviewed");
    let trogonai_harness_subagent::command::Command::Message(message) = command else {
        panic!("milestone_command builds a message branch");
    };
    let trogonai_harness_subagent::command::MessageCommand::Milestone { name } = message else {
        panic!("milestone_command builds a milestone branch");
    };
    assert_eq!(name.as_str(), "auth reviewed");
}

#[test]
fn relationship_detach_command_targets_one_child() {
    let command = relationship_detach_command(CHILD);
    let trogonai_harness_subagent::command::Command::Relationship(relationship) = command else {
        panic!("relationship_detach_command builds a relationship branch");
    };
    assert_eq!(relationship.id, SessionId::new(CHILD).expect("a session id"));
    assert_eq!(relationship.action, RelationshipAction::Detach);
}
