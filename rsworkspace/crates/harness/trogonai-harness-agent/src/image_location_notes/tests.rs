use super::*;

fn image(id: usize, snapshot: Option<&str>) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/source/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: snapshot.map(str::to_owned),
        snapshot_sha256: None,
    }
}

#[test]
fn messages_without_a_saved_image_come_back_unchanged() {
    let messages = vec![
        Message::system("rules"),
        Message::user("plain"),
        Message::User {
            content: "unsaved".to_owned(),
            images: vec![image(1, None)],
        },
    ];

    assert_eq!(
        note_attachment_locations(messages.clone(), FileReadAccess::Advertised),
        messages
    );
}

#[test]
fn each_saved_image_is_named_in_order_by_its_quoted_path() {
    let messages = vec![Message::User {
        content: "crop it".to_owned(),
        images: vec![
            image(1, Some("/s/a b.bin")),
            image(2, None),
            image(3, Some("/s/\"q\".bin")),
        ],
    }];

    let Message::User { content, images } = &note_attachment_locations(messages, FileReadAccess::Advertised)[0] else {
        panic!("a user message stays a user message");
    };

    assert_eq!(
        content,
        "[Image #1 (image/png) is saved at \"/s/a b.bin\".]\n\
             [Image #3 (image/png) is saved at \"/s/\\\"q\\\".bin\".]\n\
             crop it"
    );
    assert_eq!(images.len(), 3);
    assert!(!content.contains("/source/"));
}

#[test]
fn nothing_is_named_when_the_request_cannot_read_a_file() {
    let messages = vec![Message::User {
        content: "crop it".to_owned(),
        images: vec![image(1, Some("/s/a.bin"))],
    }];

    assert_eq!(
        note_attachment_locations(messages.clone(), FileReadAccess::NotAdvertised),
        messages
    );
}

#[test]
fn an_opaque_artifact_reference_is_not_a_location() {
    let messages = vec![Message::User {
        content: "crop it".to_owned(),
        images: vec![
            image(1, Some("trogonai-artifact:scope\tid\tbinary\timage/png\t4\tab\t-")),
            image(2, Some("component-image")),
        ],
    }];

    assert_eq!(
        note_attachment_locations(messages.clone(), FileReadAccess::Advertised),
        messages
    );
}

#[test]
fn a_request_advertising_read_file_has_file_read_access() {
    let spec = |name: &str| ToolSpec {
        name: trogonai_harness_types::ToolName::new(name).expect("a tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    };

    assert_eq!(FileReadAccess::of(&[spec("read_file")]), FileReadAccess::Advertised);
    assert_eq!(
        FileReadAccess::of(&[spec("run_command")]),
        FileReadAccess::NotAdvertised
    );
    assert_eq!(FileReadAccess::of(&[]), FileReadAccess::NotAdvertised);
}
