//! Unit tests.

use super::*;

#[test]
fn guest_failures_keep_their_distinct_host_errors() {
    assert_eq!(call_error(CallError::Denied("no".to_owned())), ToolError::Denied);
    assert_eq!(call_error(CallError::Cancelled), ToolError::Cancelled);
    assert_eq!(
        call_error(CallError::InvalidArguments("x".to_owned())),
        ToolError::InvalidRequest
    );
    assert_eq!(
        call_error(CallError::Unsupported("x".to_owned())),
        ToolError::InvalidRequest
    );
    assert_eq!(call_error(CallError::Failed("x".to_owned())), ToolError::Failed);
}

#[test]
fn host_refusals_keep_their_distinct_host_errors() {
    assert_eq!(role_error(roles::RoleCallError::Unavailable), ToolError::Unavailable);
    assert_eq!(role_error(roles::RoleCallError::Deadline), ToolError::Deadline);
    assert_eq!(
        role_error(roles::RoleCallError::Role(Box::new(CallError::Cancelled))),
        ToolError::Cancelled
    );
}

#[test]
fn an_outcome_keeps_its_error_flag_and_read_evidence() {
    let outcome = Outcome {
        content: "denied by the tool".to_owned(),
        images: Vec::new(),
        is_error: true,
        touched_paths: vec!["a.txt".to_owned()],
        coverage: None,
        read: None,
        observations: None,
    };
    let result = tool_result("c1".to_owned(), outcome);
    assert!(result.is_error);
    assert_eq!(result.call_id, "c1");
    assert_eq!(result.touched_paths, ["a.txt"]);
    assert!(matches!(&result.content[0], RichContent::Text(text) if text == "denied by the tool"));
}
