//! Unit tests for the `ask::tool_world` module.

use trogonai_harness_types::{ToolCallId, ToolName};

use super::ADMISSION_CALL_ID;

/// Pins the one invariant `assemble_ask_tool_world!`'s admission call
/// leans on to never take its `unreachable!` fallback: [`ADMISSION_CALL_ID`]
/// stays a valid tool call id.
#[test]
fn admission_call_id_is_a_valid_tool_call_id() {
    assert!(ToolCallId::new(ADMISSION_CALL_ID).is_ok());
}

/// Same invariant, for the fixed `"bash"` tool name the admission call
/// is built with.
#[test]
fn the_admission_calls_tool_name_is_a_valid_tool_name() {
    assert!(ToolName::new("bash").is_ok());
}
