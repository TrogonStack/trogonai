use super::*;
use trogonai_harness_types::{ToolCallId, ToolName};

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
fn a_call_the_catalog_does_not_authorize_settles_nothing() {
    let catalog = vec![attachment(1)];
    let mut settled = Vec::new();
    assert!(!append_authorized_vision_attempt_ids(
        &mut settled,
        &call(VISION_TOOL_NAME, r#"{"image_ids":[7],"focus":"what"}"#),
        &catalog
    ));
    assert!(settled.is_empty());
}

#[test]
fn only_a_call_trogonai_will_run_itself_counts() {
    let catalog = vec![attachment(1)];
    let arguments = r#"{"image_ids":[1],"focus":"what"}"#;

    let mut settled = Vec::new();
    assert!(
        !append_authorized_vision_attempt_ids(&mut settled, &call("read_file", arguments), &catalog),
        "another tool is not a vision attempt"
    );
    assert!(
        !append_authorized_vision_attempt_ids(
            &mut settled,
            &call(VISION_TOOL_NAME, r#"{"image_ids":[1],"focus""#),
            &catalog
        ),
        "arguments trogonai cannot parse are not an attempt"
    );
    assert!(
        !append_authorized_vision_attempt_ids(
            &mut settled,
            &ToolCall::provider_executed(
                ToolCallId::new("c1").expect("a call id"),
                ToolName::new(VISION_TOOL_NAME).expect("a tool name"),
                arguments.to_owned(),
                "already looked".to_owned(),
            ),
            &catalog
        ),
        "a call the provider ran did not go through the turn's catalog"
    );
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

fn vision_naming(source: &str) -> ToolCall {
    call(VISION_TOOL_NAME, source)
}

#[test]
fn a_call_that_is_not_vision_is_refused_while_images_are_pending() {
    let refusal = VisionRefusal::of(&call("read_file", "{}"), VisionMode::Required, VisionRoute::TextOnly);

    assert_eq!(refusal, Some(VisionRefusal::OnlyVisionMayRun));
    assert_eq!(
        refusal.expect("a refusal").kind(),
        PreparedToolBlockKind::RequiredVision
    );
}

#[test]
fn vision_itself_is_allowed_while_images_are_pending() {
    assert_eq!(
        VisionRefusal::of(
            &vision_naming(r#"{"image_ids":[1],"focus":"what"}"#),
            VisionMode::Required,
            VisionRoute::TextOnly,
        ),
        None
    );
}

#[test]
fn a_turn_that_is_not_waiting_on_images_refuses_nothing() {
    assert_eq!(
        VisionRefusal::of(&call("read_file", "{}"), VisionMode::Optional, VisionRoute::TextOnly,),
        None
    );
}

#[test]
fn vision_by_id_is_refused_when_the_provider_is_being_handed_the_bytes() {
    let refusal = VisionRefusal::of(
        &vision_naming(r#"{"image_ids":[1],"focus":"what"}"#),
        VisionMode::Optional,
        VisionRoute::NativeImages,
    );

    assert_eq!(refusal, Some(VisionRefusal::RouteCannotAnswer));
    assert_eq!(
        refusal.expect("a refusal").kind(),
        PreparedToolBlockKind::RouteUnavailable
    );
}

#[test]
fn vision_by_path_still_runs_when_the_provider_is_being_handed_the_bytes() {
    assert_eq!(
        VisionRefusal::of(
            &vision_naming(r#"{"paths":["a.png"],"focus":"what"}"#),
            VisionMode::Optional,
            VisionRoute::NativeImages,
        ),
        None
    );
}

#[test]
fn a_refused_call_is_shown_the_reason_under_its_own_name() {
    let refused = VisionRefusal::OnlyVisionMayRun.refusing(call("read_file", r#"{"path":"a.txt"}"#));

    let PreparedToolCall::Blocked {
        call: refused_call,
        kind,
        model_output,
    } = refused
    else {
        panic!("a refused call");
    };
    assert_eq!(refused_call.name.as_str(), "read_file");
    assert_eq!(kind, PreparedToolBlockKind::RequiredVision);
    assert!(model_output.contains("\"tool_name\":\"read_file\""));
    assert!(model_output.contains("Only Vision can be called"));
    assert!(model_output.contains("before using other tools"));
}

#[test]
fn a_route_refusal_says_vision_is_unavailable() {
    let refused = VisionRefusal::RouteCannotAnswer.refusing(vision_naming(r#"{"image_ids":[1],"focus":"what"}"#));

    assert_eq!(refused.blocked_kind(), Some(PreparedToolBlockKind::RouteUnavailable));
    let output = refused.into_blocked_output().expect("a refusal body");
    assert!(output.contains(NATIVE_ROUTE_UNAVAILABLE_MESSAGE));
    assert!(output.contains("native image input"));
}
