use std::rc::Rc;

use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call-1").expect("call"),
        ToolName::new(name).expect("tool"),
        arguments.to_owned(),
    )
}

#[test]
fn grouped_validation_refuses_malformed_calls_and_passes_unknown_ones_on() {
    let registry = crate::agent_turn::registry(&[], &Rc::default()).expect("registry");

    assert_eq!(
        validation(&registry, &call("ask_user_question", "{}")),
        ToolCallValidation::Valid
    );
    assert!(matches!(
        validation(&registry, &call("ask_user_question", "{")),
        ToolCallValidation::Failure(_)
    ));
    assert_eq!(
        validation(&registry, &call("mcp_server_tool", "{}")),
        ToolCallValidation::NotRegistered
    );
}
