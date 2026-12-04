use super::*;
use trogonai_harness_types::{ToolCallId, ToolName, ToolStatus};

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        arguments_json.to_owned(),
    )
}

#[test]
fn an_authorized_call_settles_its_ids_once_each() {
    let catalog = vec![attachment(1), attachment(2)];
    let mut settled = vec![2];
    assert!(append_authorized_vision_attempt_ids(
        &mut settled,
        &call(VISION_TOOL_NAME, r#"{"image_ids":[1,2],"focus":"what is written"}"#),
        &catalog
    ));
    assert_eq!(settled, vec![2, 1]);
}

#[test]
fn malformed_duplicate_unauthorized_and_path_vision_calls_settle_no_image_ids() {
    let catalog = vec![attachment(1)];
    let mut settled = Vec::new();

    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &ToolCall::local(
            ToolCallId::new("vision-malformed").expect("a call id"),
            ToolName::new(VISION_TOOL_NAME).expect("a tool name"),
            "{\"image_ids\":[1]".to_owned(),
        ),
        &catalog
    ));

    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &call(VISION_TOOL_NAME, r#"{"image_ids":[1,1],"focus":"inspect"}"#),
        &catalog
    ));

    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &call(VISION_TOOL_NAME, r#"{"image_ids":[2],"focus":"inspect"}"#),
        &catalog
    ));

    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &call(VISION_TOOL_NAME, r#"{"paths":["photo.png"],"focus":"inspect"}"#),
        &catalog
    ));
    assert!(settled.is_empty());
}

#[test]
fn only_a_call_trogonai_will_run_itself_counts() {
    let catalog = vec![attachment(1)];
    let arguments = r#"{"image_ids":[1],"focus":"what"}"#;
    let mut settled = Vec::new();

    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &call("read_file", arguments),
        &catalog
    ));
    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &call(VISION_TOOL_NAME, r#"{"image_ids":[1],"focus""#),
        &catalog
    ));
    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &ToolCall::provider_executed(
            ToolCallId::new("c1").expect("a call id"),
            ToolName::new(VISION_TOOL_NAME).expect("a tool name"),
            arguments.to_owned(),
            "already looked".to_owned(),
        ),
        &catalog
    ));
    assert!(settled.is_empty());
}

#[test]
fn a_call_naming_paths_settles_no_catalog_id() {
    let catalog = vec![attachment(1)];
    let paths = call(VISION_TOOL_NAME, r#"{"paths":["/tmp/1.png"],"focus":"what"}"#);
    let mut settled = Vec::new();
    assert!(!append_authorized_vision_attempt_ids(&mut settled, &paths, &catalog));
    assert!(vision_call_uses_paths(&paths));
    assert!(!vision_call_uses_paths(&call(
        VISION_TOOL_NAME,
        r#"{"image_ids":[1],"focus":"what"}"#
    )));
    assert!(!vision_call_uses_paths(&call(VISION_TOOL_NAME, "not json")));
}

#[test]
fn post_vision_prefill_rejection_requires_bad_request_vision_tail_and_detail() {
    let detail = "Route does not support assistant message prefill; request must end with a user message";
    let messages = vec![Message::tool_result(
        ToolCallId::new("v1").expect("a call id"),
        ToolName::new(VISION_TOOL_NAME).expect("a tool name"),
        "looked",
        ToolStatus::Success,
    )];

    assert!(is_post_vision_assistant_prefill_rejection(400, detail, &messages));
    assert!(!is_post_vision_assistant_prefill_rejection(200, detail, &messages));
    assert!(!is_post_vision_assistant_prefill_rejection(
        400,
        "other error",
        &messages
    ));
    assert!(!is_post_vision_assistant_prefill_rejection(400, detail, &[]));
    assert!(!is_post_vision_assistant_prefill_rejection(
        400,
        detail,
        &[Message::user("hello")]
    ));
    assert!(!is_post_vision_assistant_prefill_rejection(
        400,
        detail,
        &[Message::tool_result(
            ToolCallId::new("r1").expect("a call id"),
            ToolName::new("read_file").expect("a tool name"),
            "done",
            ToolStatus::Success,
        )]
    ));
}
