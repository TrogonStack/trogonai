use super::*;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};

fn image(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn user_with_images(content: &str, images: Vec<ImageAttachment>) -> Message {
    Message::User {
        content: content.to_owned(),
        images,
    }
}

fn call_id(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("a call id")
}

fn tool_name(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn vision_call(id: &str) -> ToolCall {
    ToolCall::local(
        call_id(id),
        tool_name(VISION_TOOL_NAME),
        r#"{"image_ids":[1],"focus":"x"}"#.to_owned(),
    )
}

fn vision_result(id: &str, content: &str) -> Message {
    Message::tool_result(call_id(id), tool_name(VISION_TOOL_NAME), content, ToolStatus::Error)
}

fn rejection_body() -> String {
    format!(
        r#"{{"error":{{"type":"tool_execution_failed","tool_name":"vision","message":"{NATIVE_ROUTE_UNAVAILABLE_MESSAGE}"}}}}"#
    )
}

#[test]
fn references_name_ids_and_never_paths() {
    let catalog = [image(1), image(4)];
    let references = project_image_references(&catalog).expect("ordered");
    assert_eq!(
        references,
        "<available_images>\n[Image #1]\n[Image #4]\n</available_images>"
    );
    assert!(!references.contains("/tmp"));
}

#[test]
fn an_empty_catalog_still_names_the_section() {
    assert_eq!(
        project_image_references(&[]).expect("ordered"),
        "<available_images></available_images>"
    );
}

#[test]
fn references_refuse_an_unordered_catalog_or_an_unassigned_id() {
    assert_eq!(
        project_image_references(&[image(4), image(1)]),
        Err(ProjectionError::InvalidImageCatalog)
    );
    assert_eq!(
        project_image_references(&[image(0)]),
        Err(ProjectionError::InvalidImageId)
    );
}

#[test]
fn the_text_only_view_strips_attachments_and_appends_the_list() {
    let messages = vec![
        Message::system("be brief"),
        user_with_images("what is this", vec![image(1)]),
    ];
    let projected = project_text_only_messages(&messages, 1, &[image(1)]).expect("a prompt");

    let Message::User { content, images, .. } = &projected[1] else {
        panic!("the prompt stays a prompt");
    };
    assert!(images.is_empty());
    assert_eq!(
        content,
        "what is this\n\n<available_images>\n[Image #1]\n</available_images>"
    );
}

#[test]
fn an_empty_prompt_becomes_the_list_alone() {
    let messages = vec![user_with_images("", vec![image(1)])];
    let projected = project_text_only_messages(&messages, 0, &[image(1)]).expect("a prompt");
    let Message::User { content, .. } = &projected[0] else {
        panic!("the prompt stays a prompt");
    };
    assert_eq!(content, "<available_images>\n[Image #1]\n</available_images>");
}

#[test]
fn an_empty_catalog_leaves_the_prompt_alone_but_still_strips() {
    let messages = vec![user_with_images("as written", vec![image(1)])];
    let projected = project_text_only_messages(&messages, 0, &[]).expect("no catalog");
    let Message::User { content, images, .. } = &projected[0] else {
        panic!("the prompt stays a prompt");
    };
    assert_eq!(content, "as written");
    assert!(images.is_empty());
}

#[test]
fn the_text_only_view_needs_a_prompt_to_attach_to() {
    let messages = vec![Message::system("be brief")];
    assert_eq!(
        project_text_only_messages(&messages, 0, &[image(1)]),
        Err(ProjectTextOnlyError::MissingUserMessage)
    );
    assert_eq!(
        project_text_only_messages(&messages, 9, &[image(1)]),
        Err(ProjectTextOnlyError::MissingUserMessage)
    );
    assert_eq!(
        project_text_only_messages(
            &[Message::PermissionFeedback {
                content: "yes".to_owned(),
                tool_call_id: None,
            }],
            0,
            &[image(1)],
        ),
        Err(ProjectTextOnlyError::MissingUserMessage)
    );
}

#[test]
fn a_history_without_vision_is_handed_over_unchanged() {
    let messages = vec![
        Message::user("hello"),
        Message::assistant(Some("hi".to_owned()), Vec::new()),
    ];
    assert_eq!(project_native_messages(&messages, 0), messages);
}

#[test]
fn earlier_vision_calls_and_results_are_dropped() {
    let messages = vec![
        Message::user("older"),
        Message::assistant(None, vec![vision_call("c1")]),
        vision_result("c1", "evidence"),
        Message::user("current"),
    ];
    let projected = project_native_messages(&messages, 3);
    assert_eq!(projected, vec![Message::user("older"), Message::user("current")]);
}

#[test]
fn an_assistant_message_keeps_its_text_when_only_its_vision_call_is_dropped() {
    let messages = vec![
        Message::assistant(Some("thinking".to_owned()), vec![vision_call("c1")]),
        vision_result("c1", "evidence"),
        Message::user("current"),
    ];
    let projected = project_native_messages(&messages, 2);
    assert_eq!(
        projected,
        vec![
            Message::assistant(Some("thinking".to_owned()), Vec::new()),
            Message::user("current"),
        ]
    );
}

#[test]
fn non_vision_calls_survive_beside_a_dropped_one() {
    let other = ToolCall::local(call_id("c2"), tool_name("read_file"), "{}".to_owned());
    let messages = vec![
        Message::assistant(None, vec![vision_call("c1"), other.clone()]),
        vision_result("c1", "evidence"),
        Message::user("current"),
    ];
    let projected = project_native_messages(&messages, 2);
    assert_eq!(projected[0], Message::assistant(None, vec![other]));
}

#[test]
fn this_turns_own_route_rejection_is_kept_with_its_call() {
    let messages = vec![
        Message::user("current"),
        Message::assistant(None, vec![vision_call("c1")]),
        vision_result("c1", &rejection_body()),
    ];
    assert_eq!(project_native_messages(&messages, 0), messages);
}

#[test]
fn a_rejection_from_before_this_turn_is_still_dropped() {
    let messages = vec![
        Message::assistant(None, vec![vision_call("c1")]),
        vision_result("c1", &rejection_body()),
        Message::user("current"),
    ];
    assert_eq!(project_native_messages(&messages, 2), vec![Message::user("current")]);
}

#[test]
fn a_vision_result_that_is_not_a_route_rejection_is_dropped_even_this_turn() {
    let messages = vec![
        Message::user("current"),
        Message::assistant(None, vec![vision_call("c1")]),
        vision_result("c1", "ordinary evidence"),
    ];
    assert_eq!(
        project_native_messages(&messages, 0),
        vec![Message::user("current")],
        "an assistant message left with neither text nor calls is dropped"
    );
}

#[test]
fn a_rejection_answering_a_different_call_is_not_paired() {
    let messages = vec![
        Message::user("current"),
        Message::assistant(None, vec![vision_call("c1")]),
        vision_result("c2", &rejection_body()),
    ];
    assert_eq!(
        project_native_messages(&messages, 0),
        vec![Message::user("current")],
        "an assistant message left with neither text nor calls is dropped"
    );
}

fn a_projection_of(
    catalog: &[ImageAttachment],
    provider_takes_images: bool,
    images_pending: bool,
    forbids_tool_calls: bool,
) -> Result<ProjectedRequest, RequestProjectionError> {
    let messages = vec![Message::user("look at this")];
    project_request(RequestProjectionInput {
        messages: &messages,
        current_user_message_index: 0,
        authorized_image_catalog: catalog,
        prompt_has_attachments: !catalog.is_empty(),
        images_pending,
        provider_image_support: if provider_takes_images {
            ImageInputSupport::Native
        } else {
            ImageInputSupport::NonNative
        },
        tool_result_text_limit: 64 * 1024,
        vision_tool_registered: true,
        forbids_tool_calls,
    })
}

#[test]
fn a_turn_with_no_images_is_sent_exactly_as_written() {
    let projected = a_projection_of(&[], false, false, false).expect("nothing to project");
    assert_eq!(projected.route(), VisionRoute::NativeImages);
    assert_eq!(projected.mode(), VisionMode::Optional);
    assert_eq!(projected.messages(), &[Message::user("look at this")]);
}

#[test]
fn a_provider_that_takes_image_bytes_is_handed_them() {
    let projected = a_projection_of(&[image(1)], true, true, false).expect("the native view builds");
    assert_eq!(projected.route(), VisionRoute::NativeImages);
    assert_eq!(projected.mode(), VisionMode::Optional);
}

#[test]
fn a_provider_that_takes_no_images_is_handed_ids_and_asked_to_look() {
    let projected = a_projection_of(&[image(1)], false, true, false).expect("the text view builds");
    assert_eq!(projected.route(), VisionRoute::TextOnly);
    assert_eq!(projected.mode(), VisionMode::Required);
}

#[test]
fn an_image_nothing_is_waiting_on_is_offered_rather_than_demanded() {
    let projected = a_projection_of(&[image(1)], false, false, false).expect("the text view builds");
    assert_eq!(projected.mode(), VisionMode::Optional);
}

#[test]
fn recoverys_last_word_asks_for_nothing_however_the_images_are_going_out() {
    for (provider_takes_images, pending) in [(true, true), (false, true), (false, false), (true, false)] {
        let projected = a_projection_of(&[image(1)], provider_takes_images, pending, true).expect("the view builds");
        assert_eq!(
            projected.mode(),
            VisionMode::Unavailable,
            "a final response may not call a tool"
        );
    }
}

#[test]
fn a_turn_with_images_and_no_catalog_naming_them_cannot_be_sent() {
    let messages = vec![Message::user("look at this")];
    assert_eq!(
        project_request(RequestProjectionInput {
            messages: &messages,
            current_user_message_index: 0,
            authorized_image_catalog: &[],
            prompt_has_attachments: true,
            images_pending: true,
            provider_image_support: ImageInputSupport::NonNative,
            tool_result_text_limit: 64 * 1024,
            vision_tool_registered: true,
            forbids_tool_calls: false,
        }),
        Err(RequestProjectionError::MissingAuthorizedImageCatalog)
    );
}

#[test]
fn a_turn_with_no_vision_tool_to_call_is_not_asked_to_call_one() {
    let messages = vec![Message::user("look at this")];
    let projected = project_request(RequestProjectionInput {
        messages: &messages,
        current_user_message_index: 0,
        authorized_image_catalog: &[image(1)],
        prompt_has_attachments: true,
        images_pending: false,
        provider_image_support: ImageInputSupport::NonNative,
        tool_result_text_limit: 64 * 1024,
        vision_tool_registered: false,
        forbids_tool_calls: false,
    })
    .expect("the text view builds");
    assert_eq!(projected.mode(), VisionMode::Unavailable);
}
